//! 应用状态机与事件循环。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use ratatui::crossterm::execute;

use crate::bootstrap::{self, Bootstrapped};
use crate::cli::{self, Cli};
use chrono::Datelike;

use crate::domain::constants::{DEFAULT_PER_DAY, REVIEW_RATIO_MAX};
use crate::domain::flow::PracticeStepTemplateId;
use crate::domain::flow::get_flow_config;
use crate::domain::flow::navigator::{Notice, NoticeLevel};
use crate::domain::rng::{self, Rng, shuffle};
use crate::domain::session::{PracticeSession, cache_from_compact, cache_to_compact};
use crate::domain::shortcut::{ShortcutAction, ShortcutMap};
use crate::domain::statistics::{DailyAggregate, DayTotals};
use crate::domain::study_task::{create_shuffle_task, create_study_task, effective_review_ratio};
use crate::domain::timer;
use crate::domain::types::{
    BaseState, Dict, PracticeCacheCompact, PracticeState, SettingState, Statistics, TaskWords,
    Word, WordPracticeMode, WordPracticeType,
};
use crate::domain::typing::{KeyInput, TypingContext, TypingEngine, TypingEvent, TypingNotice};
use crate::logging;
use crate::paths::Paths;
use crate::store::{FileStore, LoadStatus};

pub mod action;
pub mod buttons;
pub mod dicts;
pub mod focus;
pub mod keymap;
pub mod mouse;
pub mod screen;
pub mod stats_cache;
pub mod words_cache;

pub use action::Action;
pub use dicts::{DictEntry, DictEntryKind};
pub use focus::FocusDir;
pub use screen::{ContentKind, ListPage};
pub use stats_cache::StatsCache;
pub use words_cache::WordsFilterCache;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Home,
    Practice,
    WordTest,
    Words,
    Articles,
    ArticlePractice,
    Flows,
    DictPicker,
    Stats,
    Settings,
    Shortcuts,
    /// 「高级 FSRS」子屏：从设置页 FSRS 分区的入口行进入。
    AdvFsrs,
    Help,
}

/// 帮助页的分页。
///
/// 上游把「FAQ」「关于」「反馈」拆成 help / about / feedback 三个页面，其中
/// about 与 feedback 渲染的是同一个 `About.vue`；终端里合并成一个帮助页的
/// 分页条：快捷键（TUI 自己的键位总览）、常见问题、关于与反馈。帮助页仍是
/// 一个屏幕（`Screen::Help`），入口与返回语义不变。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HelpTab {
    /// 快捷键总览，打开帮助时的默认分页。
    #[default]
    Shortcuts,
    /// 常见问题。
    Faq,
    /// 关于与反馈（对应上游 about / feedback 两页）。
    About,
}

impl HelpTab {
    /// 全部分页，顺序即分页条上的顺序。
    pub const ALL: [HelpTab; 3] = [Self::Shortcuts, Self::Faq, Self::About];
    /// 分页数量（`ALL` 的长度）。
    pub const COUNT: usize = Self::ALL.len();

    /// 分页条上的标签。
    pub fn label(self) -> &'static str {
        match self {
            Self::Shortcuts => "快捷键",
            Self::Faq => "常见问题",
            Self::About => "关于与反馈",
        }
    }

    /// 左移一页；到第一页停住（不回绕，与全站方向键一致）。
    pub fn prev(self) -> Self {
        match self {
            Self::Shortcuts => Self::Shortcuts,
            Self::Faq => Self::Shortcuts,
            Self::About => Self::Faq,
        }
    }

    /// 右移一页；到最后一页停住（不回绕）。
    pub fn next(self) -> Self {
        match self {
            Self::Shortcuts => Self::Faq,
            Self::Faq => Self::About,
            Self::About => Self::About,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub message: String,
    pub level: NoticeLevel,
    pub until: i64,
}

/// 跳组弹层的状态。
#[derive(Clone, Debug)]
pub struct GroupPickerState {
    pub cursor: usize,
}

/// 练习模式选择弹层的状态。
#[derive(Clone, Debug)]
pub struct ModePickerState {
    pub cursor: usize,
}

/// 进行中的文章练习。
#[derive(Clone, Debug)]
pub struct ArticlePracticeState {
    pub article_id: i64,
    pub title: String,
    /// 全部句子（段落展开后按顺序）
    pub sentences: Vec<crate::domain::article::Sentence>,
    /// 每个段落在 `sentences` 里的起始下标（渲染分段用）
    pub section_starts: Vec<usize>,
    /// 当前句下标
    pub index: usize,
    /// 跟打状态
    pub typing: crate::domain::article::SentenceTyping,
    /// 已完成的句子数
    pub finished: usize,
    /// 出现错误的句子数
    pub wrong_sentences: usize,
    /// 本轮用时（毫秒）
    pub spend: i64,
    /// 是否显示当前句译文（`Ctrl+Z` 切换，与练习页的「切换翻译」同一个键）
    pub show_translate: bool,
    /// 计时是否暂停（`Ctrl+,` 切换，与练习页的「暂停计时」同一个键）
    pub paused: bool,
}

/// 流程列表项：内置流程 + 自建流程。
#[derive(Clone, Debug)]
pub struct FlowEntry {
    pub id: String,
    pub name: String,
    pub config: crate::domain::flow::PracticeFlowConfig,
    /// 是否是自建流程
    pub custom: bool,
    /// 是否是「下一轮练习真正会跑的流程」——流程页的 `●` 只看这个字段。
    ///
    /// 由 `App::effective_flow_id` 统一判定，内置行与自建行不会同时为
    /// `true`；「自定义流程」模式下还没启用自建流程时没有任何一行是
    /// `true`（此时开练会被拒绝）。
    pub active: bool,
    /// 是否是 `flows.json` 里被启用的自建流程（内置行恒为 `false`）。
    ///
    /// 「已启用」不等于「生效」：练习模式不是「自定义流程」时它不会生效，
    /// 列表只在行尾标「（已启用）」，不占用 `●`。
    pub enabled: bool,
}

/// 词条编辑弹层：单词 / 音标 / 释义 / 笔记四个字段。
#[derive(Clone, Debug)]
pub struct WordEditState {
    /// 原词在词表里的下标；`None` 表示新增
    pub index: Option<usize>,
    pub word: String,
    pub phonetic: String,
    pub translation: String,
    pub note: String,
    /// 当前编辑的字段
    pub field: usize,
}

impl WordEditState {
    pub const FIELDS: usize = 4;

    /// 当前字段的可变引用。
    pub fn current(&mut self) -> &mut String {
        match self.field {
            0 => &mut self.word,
            1 => &mut self.phonetic,
            2 => &mut self.translation,
            _ => &mut self.note,
        }
    }
}

/// 单词测试的进行中状态。
#[derive(Clone, Debug)]
pub struct WordTestState {
    /// 题目词表
    pub words: Vec<crate::domain::types::Word>,
    /// 候选词池（整本词库）
    pub pool: Vec<crate::domain::types::Word>,
    /// 当前题号
    pub index: usize,
    /// 当前题
    pub question: Option<crate::domain::types::Question>,
    /// 已选答案的下标
    pub selected: Option<usize>,
    /// 答对数
    pub correct: usize,
    /// 答错数
    pub wrong: usize,
}

impl WordTestState {
    /// 当前题的答案词（朗读当前词时用）。
    ///
    /// 对齐上游 `words-test/[id].vue` 的 `currentWord`：取
    /// `candidates[correctIndex]`，也就是正在被测试的那个词。
    pub fn answer_word(&self) -> Option<&str> {
        let question = self.question.as_ref()?;
        question
            .candidates
            .get(question.correct_index)
            .map(|candidate| candidate.word.word.as_str())
    }
}

/// 「收藏到指定词典」弹层的状态。
#[derive(Clone, Debug)]
pub struct CollectPickerState {
    pub cursor: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditTarget {
    PerDay,
    Ratio,
    Repeat,
    RepeatCustom,
    WaitMs,
    SpaceCooldown,
    EasyLimit,
    GoodLimit,
    HardLimit,
    Retention,
    /// 单词笔记（自由文本，不是数字）
    Note,
    /// 发音倍速
    WordSoundSpeed,
    /// 新建词典的名字（自由文本）
    DictName,
    /// FSRS 最大间隔（天，1 ~ 36500）
    MaximumInterval,
    /// FSRS 权重 `w[index]`：浮点，按 `fsrs::weight_bounds` 夹取
    Weight(usize),
}

impl EditTarget {
    /// 数字行的合法区间（设置页输入按此夹取）。
    ///
    /// 区间只在这里定义一次：`App::apply_number_value` 用它夹取，
    /// `tests/docs.rs` 用它生成 `docs/settings.md` 的「可选值 / 范围」列，
    /// 所以改上限时文档测试会跟着变红（issue #34）。
    ///
    /// `PerDay` 的上限是「当前词库词数」、随词库变化，`Note` / `DictName` /
    /// `Weight` 各自走文本输入或 `weight_bounds`，都不给固定区间。
    pub fn range(self) -> Option<(i64, i64)> {
        match self {
            EditTarget::Ratio => Some((0, REVIEW_RATIO_MAX)),
            EditTarget::Repeat | EditTarget::RepeatCustom => Some((1, 100)),
            EditTarget::WaitMs | EditTarget::SpaceCooldown => Some((0, 10_000)),
            EditTarget::EasyLimit | EditTarget::GoodLimit | EditTarget::HardLimit => Some((0, 20)),
            EditTarget::Retention => Some((50, 99)),
            EditTarget::WordSoundSpeed => Some((50, 300)),
            EditTarget::MaximumInterval => Some((1, crate::domain::fsrs::MAX_INTERVAL_DAYS as i64)),
            EditTarget::PerDay
            | EditTarget::Note
            | EditTarget::DictName
            | EditTarget::Weight(_) => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct EditState {
    pub target: EditTarget,
    pub buffer: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingKind {
    Mode,
    Theme,
    SoundType,
    Bool,
    Number(EditTarget),
    /// 动作行：按下后弹确认框，确认即执行携带的 `ConfirmAction`。
    Action(ConfirmAction),
    /// 入口行：按下后进入快捷键编辑页。
    Shortcuts,
    /// 入口行：按下后进入「高级 FSRS」子屏（最大间隔 / 权重 / 调度开关）。
    AdvancedFsrs,
    /// 音频来源：系统 TTS / 有道发音
    AudioSource,
}

/// 设置页的行（顺序即展示顺序）。
///
/// 分区由 `src/ui/settings.rs` 的 `SECTIONS` 划分：通用 → 音频 → 复习 →
/// 键入 → 显示 → FSRS → 其他。分区起点用行 key 定位，因此这里的顺序必须
/// 与 `SECTIONS` 里的起点一致（见 `docs/settings.md` 的「分区与顺序」）。
pub const SETTING_ROWS: &[(&str, SettingKind)] = &[
    // 通用
    ("word_practice_mode", SettingKind::Mode),
    ("theme", SettingKind::Theme),
    ("sound_type", SettingKind::SoundType),
    ("big_word", SettingKind::Bool),
    ("shortcut_settings", SettingKind::Shortcuts),
    // 音频
    ("keyboard_sound", SettingKind::Bool),
    ("effect_sound", SettingKind::Bool),
    ("word_sound", SettingKind::Bool),
    ("article_sound", SettingKind::Bool),
    ("tts_source", SettingKind::AudioSource),
    (
        "word_sound_speed",
        SettingKind::Number(EditTarget::WordSoundSpeed),
    ),
    // 复习
    // 每日词数：主页/词库页的 +/- 只能按 5 步进，这里提供精确输入入口。
    ("daily_words", SettingKind::Number(EditTarget::PerDay)),
    ("word_review_ratio", SettingKind::Number(EditTarget::Ratio)),
    ("auto_random_review", SettingKind::Bool),
    ("ignore_simple_word", SettingKind::Bool),
    // 键入
    ("auto_next_word", SettingKind::Bool),
    ("repeat_count", SettingKind::Number(EditTarget::Repeat)),
    (
        "repeat_custom_count",
        SettingKind::Number(EditTarget::RepeatCustom),
    ),
    ("wait_time", SettingKind::Number(EditTarget::WaitMs)),
    (
        "space_cooldown",
        SettingKind::Number(EditTarget::SpaceCooldown),
    ),
    ("input_wrong_clear", SettingKind::Bool),
    ("ignore_case", SettingKind::Bool),
    // 显示
    ("show_word_question", SettingKind::Bool),
    ("show_etymology", SettingKind::Bool),
    ("show_near_word", SettingKind::Bool),
    ("show_usage_tips", SettingKind::Bool),
    // FSRS
    (
        "fsrs_easy_limit",
        SettingKind::Number(EditTarget::EasyLimit),
    ),
    (
        "fsrs_good_limit",
        SettingKind::Number(EditTarget::GoodLimit),
    ),
    (
        "fsrs_hard_limit",
        SettingKind::Number(EditTarget::HardLimit),
    ),
    (
        "request_retention",
        SettingKind::Number(EditTarget::Retention),
    ),
    // 高级 FSRS：最大间隔、21 个权重与调度开关。这些参数都在调度器里
    // 生效，但不适合挤进设置页主列表（21 个权重会把列表撑得太长），
    // 因此另开一个子屏，入口放在 FSRS 分区的最后一行。
    ("advanced_fsrs", SettingKind::AdvancedFsrs),
    // 其他
    (
        "reset_practice_progress",
        SettingKind::Action(ConfirmAction::ResetPractice),
    ),
    (
        "clear_all_data",
        SettingKind::Action(ConfirmAction::ClearAllData),
    ),
];

/// 布尔型设置行的字段映射。
///
/// 「设置行 key → `SettingState` 字段」只在这里写一次：设置页显示
/// （`ui::settings`）、切换（`App::toggle_setting_bool`）与文档生成
/// （`tests/docs.rs` 的 `docs/settings.md` 默认值列）共用同一份映射，
/// 新增布尔行时不会出现三处各写一份、漏改其中一处的情况。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoolSetting {
    AutoRandomReview,
    IgnoreSimpleWord,
    AutoNextWord,
    InputWrongClear,
    IgnoreCase,
    ShowWordQuestion,
    ShowEtymology,
    ShowNearWord,
    ShowUsageTips,
    BigWord,
    KeyboardSound,
    EffectSound,
    WordSound,
    ArticleSound,
}

impl BoolSetting {
    /// 按设置行 key 查字段；不是布尔行返回 `None`。
    pub fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "auto_random_review" => Self::AutoRandomReview,
            "ignore_simple_word" => Self::IgnoreSimpleWord,
            "auto_next_word" => Self::AutoNextWord,
            "input_wrong_clear" => Self::InputWrongClear,
            "ignore_case" => Self::IgnoreCase,
            "show_word_question" => Self::ShowWordQuestion,
            "show_etymology" => Self::ShowEtymology,
            "show_near_word" => Self::ShowNearWord,
            "show_usage_tips" => Self::ShowUsageTips,
            "big_word" => Self::BigWord,
            "keyboard_sound" => Self::KeyboardSound,
            "effect_sound" => Self::EffectSound,
            "word_sound" => Self::WordSound,
            "article_sound" => Self::ArticleSound,
            _ => return None,
        })
    }

    /// 当前取值。
    pub fn get(self, settings: &SettingState) -> bool {
        match self {
            Self::AutoRandomReview => settings.auto_add_random_review_when_no_due,
            Self::IgnoreSimpleWord => settings.ignore_simple_word,
            Self::AutoNextWord => settings.auto_next_word,
            Self::InputWrongClear => settings.input_wrong_clear,
            Self::IgnoreCase => settings.ignore_case,
            Self::ShowWordQuestion => settings.show_word_question,
            Self::ShowEtymology => settings.show_etymology_and_rel_words,
            Self::ShowNearWord => settings.show_near_word,
            Self::ShowUsageTips => settings.show_usage_tips,
            Self::BigWord => settings.tui_big_word,
            Self::KeyboardSound => settings.keyboard_sound,
            Self::EffectSound => settings.effect_sound,
            Self::WordSound => settings.word_sound,
            Self::ArticleSound => settings.article_sound,
        }
    }

    /// 写回取值。
    pub fn set(self, settings: &mut SettingState, value: bool) {
        match self {
            Self::AutoRandomReview => settings.auto_add_random_review_when_no_due = value,
            Self::IgnoreSimpleWord => settings.ignore_simple_word = value,
            Self::AutoNextWord => settings.auto_next_word = value,
            Self::InputWrongClear => settings.input_wrong_clear = value,
            Self::IgnoreCase => settings.ignore_case = value,
            Self::ShowWordQuestion => settings.show_word_question = value,
            Self::ShowEtymology => settings.show_etymology_and_rel_words = value,
            Self::ShowNearWord => settings.show_near_word = value,
            Self::ShowUsageTips => settings.show_usage_tips = value,
            Self::BigWord => settings.tui_big_word = value,
            Self::KeyboardSound => settings.keyboard_sound = value,
            Self::EffectSound => settings.effect_sound = value,
            Self::WordSound => settings.word_sound = value,
            Self::ArticleSound => settings.article_sound = value,
        }
    }
}

/// 「高级 FSRS」子屏的行（顺序即展示顺序）。
///
/// 分 4 组：留存率与间隔（2 行）→ 调度开关（2 行）→ 21 个权重 → 恢复默认。
/// 分组标题由 `src/ui/adv_fsrs.rs` 的 `SECTIONS` 按行下标定位，因此这里的
/// 顺序必须与它一致；`tests/adv_fsrs.rs` 锁着「26 行、21 个权重」这个形状。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdvFsrsRow {
    /// 目标留存率（复用设置页的 `EditTarget::Retention`）
    Retention,
    /// 间隔上限（天）
    MaximumInterval,
    /// 间隔抖动
    EnableFuzz,
    /// 是否经过学习步进（关闭后改用长期调度器）
    EnableShortTerm,
    /// 第 `index` 个权重
    Weight(usize),
    /// 恢复默认参数
    Reset,
}

impl AdvFsrsRow {
    /// FSRS-6 的权重个数。
    pub const WEIGHT_COUNT: usize = 21;

    /// 全部行：4 个开关 / 数值行 + 21 个权重 + 1 个重置行。
    pub const ALL: [AdvFsrsRow; 26] = [
        AdvFsrsRow::Retention,
        AdvFsrsRow::MaximumInterval,
        AdvFsrsRow::EnableFuzz,
        AdvFsrsRow::EnableShortTerm,
        AdvFsrsRow::Weight(0),
        AdvFsrsRow::Weight(1),
        AdvFsrsRow::Weight(2),
        AdvFsrsRow::Weight(3),
        AdvFsrsRow::Weight(4),
        AdvFsrsRow::Weight(5),
        AdvFsrsRow::Weight(6),
        AdvFsrsRow::Weight(7),
        AdvFsrsRow::Weight(8),
        AdvFsrsRow::Weight(9),
        AdvFsrsRow::Weight(10),
        AdvFsrsRow::Weight(11),
        AdvFsrsRow::Weight(12),
        AdvFsrsRow::Weight(13),
        AdvFsrsRow::Weight(14),
        AdvFsrsRow::Weight(15),
        AdvFsrsRow::Weight(16),
        AdvFsrsRow::Weight(17),
        AdvFsrsRow::Weight(18),
        AdvFsrsRow::Weight(19),
        AdvFsrsRow::Weight(20),
        AdvFsrsRow::Reset,
    ];

    /// 行名：数值 / 开关行走 i18n，权重行拼成 `w[n] 含义`。
    pub fn label(self) -> String {
        match self {
            Self::Retention => crate::domain::i18n::tr("request_retention"),
            Self::MaximumInterval => crate::domain::i18n::tr("maximum_interval"),
            Self::EnableFuzz => crate::domain::i18n::tr("enable_fuzz"),
            Self::EnableShortTerm => crate::domain::i18n::tr("enable_short_term"),
            Self::Weight(index) => format!("w[{index}] {}", weight_label(index)),
            Self::Reset => crate::domain::i18n::tr("reset_fsrs_parameters"),
        }
    }
}

/// 21 个权重各自在 FSRS-6 算法里的角色（与 `src/domain/fsrs.rs` 的参数夹取
/// 注释一一对应），供「高级 FSRS」页拼行名。
pub fn weight_label(index: usize) -> &'static str {
    const LABELS: [&str; AdvFsrsRow::WEIGHT_COUNT] = [
        "初始稳定性 · Again",
        "初始稳定性 · Hard",
        "初始稳定性 · Good",
        "初始稳定性 · Easy",
        "初始难度",
        "初始难度指数",
        "难度变化率",
        "难度回归均值",
        "稳定性增长指数",
        "稳定性衰减指数",
        "检索难度系数",
        "遗忘稳定性基数",
        "遗忘难度幂",
        "遗忘稳定性幂",
        "遗忘系数",
        "Hard 惩罚",
        "Easy 加成",
        "短期稳定性指数",
        "短期偏移",
        "短期衰减",
        "衰减系数",
    ];
    LABELS.get(index).copied().unwrap_or("未知权重")
}

/// 权重保留的小数位数：显示、编辑预填、输入限制与保存归一都取这一个值。
///
/// 四处必须一致——只让其中一处按别的精度走，用户打开输入框再保存就会把
/// 参数悄悄改掉。
pub const WEIGHT_DECIMALS: usize = 6;

/// 权重的显示 / 编辑文本：最多 6 位小数，去掉末尾的 `0`（`0.2120` → `0.212`）。
///
/// 显示与编辑预填共用它：两处格式不一致时，用户一打开输入框再保存就会
/// 把精度悄悄改掉。
pub fn weight_text(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    let mut text = format!("{:.*}", WEIGHT_DECIMALS, value);
    while text.contains('.') && text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}

/// 把权重归一到 [`weight_text`] 的精度（最多 [`WEIGHT_DECIMALS`] 位小数）。
///
/// 输入框只让敲 6 位小数，保存时也按 6 位归一，于是「显示值 == 存储值 ==
/// 再次编辑的预填值」：打开权重行再直接回车不会改动参数。手改
/// `setting.json` 写进更多位小数时，下一次在界面上保存该行同样归一到 6 位
/// （界面本来也只显示 6 位）。
fn normalize_weight(value: f64) -> f64 {
    // 与 `weight_text` 同一套取舍：先按同样的小数位格式化，再解析回来。
    format!("{:.*}", WEIGHT_DECIMALS, value)
        .parse()
        .unwrap_or(value)
}

/// 结算对应的练习类型。
///
/// 结算弹层最初只服务单词练习会话。文章跟打没有会话，直接复用同一份
/// `SummaryData` 时只能把「词典进度 / 新词 / 复习」这些单词口径字段填成
/// 占位值——界面上会同时出现「学习进度 0 / N」与「已完成」、空的本周记录，
/// 而且三个按钮都落到无会话时回主页的兜底路径。把类型显式建模后，
/// 文章结算有自己的指标、文案与去向。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SummaryKind {
    /// 单词练习会话（`finish_session`）与单词测试（`finish_word_test`）。
    #[default]
    Word,
    /// 文章跟打（`finish_article_practice`）。
    Article {
        /// 文章 id——「重打本篇」按它从文章列表里找回同一篇。
        article_id: i64,
        /// 文章标题，结算弹层里直接显示。
        title: String,
    },
}

/// 结算弹层的按钮焦点。
///
/// 三个按钮固定是「继续 / 重学 / 主页」（文章结算是「返回列表 / 重打本篇 /
/// 主页」），方向键在它们之间移动，到边停、不回绕。默认选中「继续」，与修复前
/// 「`Enter` 即继续」的默认行为一致。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SummaryButton {
    #[default]
    Continue,
    Relearn,
    Home,
}

impl SummaryButton {
    /// 按方向移动焦点（`delta < 0` 向左/上，`> 0` 向右/下）；到边停、不回绕。
    pub(crate) fn shifted(self, delta: i32) -> Self {
        let index = match self {
            Self::Continue => 0,
            Self::Relearn => 1,
            Self::Home => 2,
        };
        match (index + delta).clamp(0, 2) {
            0 => Self::Continue,
            1 => Self::Relearn,
            _ => Self::Home,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SummaryData {
    /// 结算类型：单词会话与文章跟打的指标、按钮文案和去向都不同。
    pub kind: SummaryKind,
    pub spend_ms: i64,
    pub accuracy: u32,
    pub new_words: usize,
    pub review: usize,
    pub wrong: usize,
    pub last_learn_index: usize,
    pub length: usize,
    pub complete: bool,
    /// 错词 Top10：(单词, 错误次数)，按次数倒序
    pub wrong_top: Vec<(String, i64)>,
    /// 本周周一~周日的学习记录（只统计当前词典，与上游口径一致）
    pub week_days: [Option<DayTotals>; 7],
    /// 结算按钮焦点：`←`/`→` 等方向键移动，`Enter` 执行选中的按钮。
    ///
    /// 每次结算都重新构造 `SummaryData`，因此焦点自然回到默认的「继续」。
    pub focus: SummaryButton,
}

impl SummaryData {
    /// 结算进度条的百分比：分子分母来自同一口径（单词取词典有效词数，
    /// 文章取句子数），公式与词典进度共用 [`crate::domain::types::percent_of`]。
    pub fn percent(&self) -> u32 {
        if self.complete {
            return 100;
        }
        crate::domain::types::percent_of(self.last_learn_index, self.length)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmAction {
    Quit,
    /// 只删断点缓存，学习记录与设置不变。
    ResetPractice,
    /// 存档恢复默认：`dict.json` + `setting.json` + 断点缓存，对齐上游「清除所有数据」。
    ClearAllData,
    /// 只把 `fsrsParameters` 恢复默认（高级 FSRS 页的「恢复默认」行）。
    ResetFsrs,
}

/// 确认框文案：与动作一一对应，供键盘与鼠标路径共用。
pub fn confirm_message(action: ConfirmAction) -> String {
    match action {
        ConfirmAction::Quit => "确定退出 Type Words 吗？".to_string(),
        ConfirmAction::ResetPractice => "确定清空当前练习进度吗？".to_string(),
        ConfirmAction::ClearAllData => crate::domain::i18n::tr("clear_all_data_confirm"),
        ConfirmAction::ResetFsrs => {
            "恢复默认 FSRS 参数？将覆盖目标留存率、最大间隔、调度开关、21 个权重与学习 / 重学步进。"
                .to_string()
        }
    }
}

/// 确认弹层的按钮焦点。
///
/// 弹层里固定两个按钮「确认 / 取消」，方向键只能在这两者之间移动，到边停。
/// 默认选中「确认」，与修复前「`Enter` 即确认」的默认行为一致。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConfirmFocus {
    #[default]
    Accept,
    Cancel,
}

impl ConfirmFocus {
    /// 按方向移动焦点（`delta < 0` 向左/上，`> 0` 向右/下）；到边停、不回绕。
    pub(crate) fn shifted(self, delta: i32) -> Self {
        let index = if self == Self::Accept { 0 } else { 1 };
        match (index + delta).clamp(0, 1) {
            0 => Self::Accept,
            _ => Self::Cancel,
        }
    }
}

/// 确认弹层：消息 + 待执行动作 + 按钮焦点。
#[derive(Clone, Debug)]
pub struct ConfirmState {
    pub message: String,
    pub action: ConfirmAction,
    /// 当前选中的按钮：`←`/`↑`/`Shift+Tab` 到「确认」，`→`/`↓`/`Tab` 到「取消」。
    pub focus: ConfirmFocus,
}

impl ConfirmState {
    pub fn new(message: impl Into<String>, action: ConfirmAction) -> Self {
        Self {
            message: message.into(),
            action,
            focus: ConfirmFocus::default(),
        }
    }

    /// 移动按钮焦点（`-1` → 确认、`+1` → 取消），到边停、不回绕。
    pub fn move_focus(&mut self, delta: i32) {
        self.focus = self.focus.shifted(delta);
    }
}

/// 本次运行内可能读不出来的三份存档。
///
/// 读不到 ≠ 内容坏了：不隔离、不删除、不写回默认值。用枚举而不是文件名
/// 字面量做分发，是为了让保存 / 删除入口的跳过判定在编译期就跟文件一一对应
/// ——文件名拼错会让保护静默失效，而 `match` 漏掉一项编译不过。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnreadableSave {
    PracticeWord,
    ArticlePractice,
    Flows,
}

impl UnreadableSave {
    /// 文件名（提示文案与日志用）。
    fn file_name(self) -> &'static str {
        match self {
            Self::PracticeWord => crate::store::PRACTICE_FILE_NAME,
            Self::ArticlePractice => crate::store::PRACTICE_ARTICLE_FILE_NAME,
            Self::Flows => crate::domain::flow::store::FILE_NAME,
        }
    }
}

enum DictSelection<'a> {
    Startup(Option<&'a str>),
    Interactive(&'a str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PracticeStats {
    Unrecorded,
    /// 已结算进内存，重试时只需写盘，不能再次累加。
    PendingSave,
    Saved,
}

pub struct App {
    /// 解析后的路径（新建词典、写词条文件时需要）
    pub paths: Option<crate::paths::Paths>,
    pub boot: Bootstrapped,
    pub store: FileStore,
    pub screen: Screen,
    /// 主页键盘焦点身份；`None` 表示没有选中。
    ///
    /// 存身份而不是列表下标：终端尺寸 / 练习模式名 / 词库数量 / 区块显隐都会
    /// 改变可聚焦列表，下标会指到另一个按钮。身份每次按键 / Enter / 绘制前
    /// 按当前布局解析，失效时干净地清空（见 `ui::focus`）。
    pub focus: Option<crate::ui::focus::FocusId>,
    /// 内容区上一次的选择：从导航栏切回内容区时恢复，避免丢选中。
    pub last_content_focus: Option<crate::ui::target::ContentId>,
    /// 最近一次绘制用的终端区域。
    ///
    /// 键盘焦点导航要靠布局算几何，而 `on_key` 不经过渲染；事件循环每帧
    /// 把它同步成当前终端尺寸，测试用 [`App::set_viewport`] 显式设置。
    pub viewport: ratatui::layout::Rect,
    pub session: Option<PracticeSession>,
    pub typing: TypingEngine,
    pub stat: PracticeState,
    pub rng: Rng,
    pub seed: u64,
    pub toasts: Vec<Toast>,
    pub quit: bool,
    pub dict_cursor: usize,
    pub settings_cursor: usize,
    /// 「高级 FSRS」页的光标（`AdvFsrsRow::ALL` 的下标）。
    pub adv_fsrs_cursor: usize,
    pub edit: Option<EditState>,
    pub confirm: Option<ConfirmState>,
    pub summary: Option<SummaryData>,
    pub identify_select: Option<usize>,
    pub stats_scroll: u16,
    /// 统计页视图：false = 日历，true = 按词典
    pub stats_by_dict: bool,
    /// 统计页日历显示的月份（年, 月）
    pub stats_month: (i32, u32),
    /// 统计页日历选中的日期
    pub stats_day: chrono::NaiveDate,
    /// 帮助页当前分页（快捷键 / 常见问题 / 关于与反馈）。
    pub help_tab: HelpTab,
    pub help_scroll: u16,
    /// 键入练习页底部动作按钮的选中下标（行优先，见 [`buttons`]）。
    ///
    /// `None` 表示没有选中：方向键与 `Enter` 仍属于键入 / 键位表，这也是
    /// 刚进练习页的状态。存下标而不是身份，是因为两个练习页的按钮表固定，
    /// 换页时 `set_screen` 会清空它。
    pub typing_button: Option<usize>,
    pub show_toolbar: bool,
    pub show_panel: bool,
    pub show_meta: bool,
    /// 快捷键表（由设置派生，改绑后需调用 `refresh_shortcuts`）
    pub shortcuts: ShortcutMap,
    /// 快捷键编辑页的当前行
    pub shortcut_cursor: usize,
    /// 正在捕获新的键位
    pub shortcut_capturing: bool,
    /// 练习模式选择弹层
    pub mode_picker: Option<ModePickerState>,
    /// 单词测试（一题 4 选 1）
    pub word_test: Option<WordTestState>,
    /// 单词测试本轮的用时（毫秒）
    pub word_test_spend: i64,
    /// 正常结算与中途退出共用，确保同一轮只入账一次。
    practice_stats: PracticeStats,
    /// 词条管理页的光标（过滤后的下标）
    pub words_cursor: usize,
    /// 词条管理页的搜索词
    pub words_filter: String,
    /// 词条管理页：搜索框是否有焦点（有焦点时普通按键输入搜索词）
    pub words_search_focus: bool,
    /// 词条管理页：批量标记模式下已勾选的词（原始下标）
    pub words_marked: Vec<usize>,
    /// 词条管理页：排序方式
    pub words_sort: crate::domain::wordbook::SortOrder,
    /// 词条页过滤结果的缓存（见 [`WordsFilterCache`]）。
    ///
    /// 一帧里过滤会被问 6 次，每次都是 O(词数) 全量扫描；缓存键由词典 /
    /// 词数 / 搜索词 / 词表版本组成，键不变就复用。用 `RefCell` 是因为
    /// 渲染路径只有 `&App`（`ui` 只读、不改状态），而缓存是纯派生数据，
    /// 不参与任何语义判定。
    words_cache: RefCell<WordsFilterCache>,
    /// 按日聚合的缓存（见 [`StatsCache`]）。
    ///
    /// 与 `words_cache` 同一套做法：主页 / 统计页一帧要问好几次聚合，而渲染
    /// 路径只有 `&App`；缓存是纯派生数据，不参与任何语义判定。
    stats_cache: RefCell<StatsCache>,
    /// 当前词典词表的版本号：词条增删改、排序、换词典时推进。
    ///
    /// 词数不变但内容变了的改动（排序、改词条）只能靠它让缓存失效，
    /// 由私有方法 `App::touch_words` 推进。
    words_rev: u64,
    /// 词条编辑弹层
    pub word_edit: Option<WordEditState>,
    /// 文章书本列表（`Assets` → 目录项）
    pub article_books: Vec<crate::domain::article::ArticleBook>,
    /// 当前书本里的文章
    pub article_list: Vec<crate::domain::article::Article>,
    /// 文章书本列表的光标
    pub article_book_cursor: usize,
    /// 文章列表的光标
    pub article_cursor: usize,
    /// 文章页当前所在的栏：`true` = 左栏（书本），`false` = 右栏（文章）。
    pub article_pane_left: bool,
    /// 进行中的文章练习
    pub article_practice: Option<ArticlePracticeState>,
    /// 文章跟打的断点缓存（启动/进入文章页时读入，离开时刷新）。
    ///
    /// 只用于在文章列表里标出「上次跟到第几句」、并在选中同一篇时续打；
    /// 启动时不会凭它把用户直接丢进跟打页。`None` 表示没有可续的缓存。
    pub article_resume: Option<crate::domain::article::ArticleCache>,
    /// 自定义练习流程存档
    pub flow_store: crate::domain::flow::store::FlowStore,
    /// 流程列表的光标
    pub flow_cursor: usize,
    /// 是否在编辑流程结构
    pub flow_editing: bool,
    /// 编辑时所在节点
    pub flow_node_cursor: usize,
    /// 编辑时所在步骤
    pub flow_step_cursor: usize,
    /// 跳组弹层
    pub group_picker: Option<GroupPickerState>,
    /// 「收藏到指定词典」弹层
    pub collect_picker: Option<CollectPickerState>,
    pub task_preview: Option<(usize, usize, usize)>,
    pub today_spend: i64,
    pub today_new: usize,
    pub today_review: usize,
    pub today_wrong: usize,
    pub fatal: Option<String>,
    pub last_activity: i64,
    last_timer_tick: i64,
    /// 单词断点缓存当前是否可恢复（版本可读且内容非空）。
    ///
    /// 主页每次重绘都要问「有没有上次任务」，所以在启动与恢复流程里读一次
    /// 缓存、把结论存在这里；渲染路径上不碰磁盘。文件存在但版本不受支持或
    /// 已损坏时为 `false`——否则主页会一直挂着「上次任务」，按 Enter 却
    /// 静默新建。
    saved_practice_resumable: bool,
    /// 本次运行内读不出来的存档（原因，含路径）。
    ///
    /// 读不到 ≠ 内容坏了：不隔离、不删除、不恢复，本次运行内对这份文件只读
    /// ——保存 / 删除入口跳过，退出时也不把默认值写进去。`None` 表示可正常读写。
    practice_unreadable: Option<String>,
    article_unreadable: Option<String>,
    flows_unreadable: Option<String>,
    /// 已经提示过「读不出来，本次不会写入」的存档。
    ///
    /// 按文件各提示一次：两份缓存同时读不出来时，只报第一份会让另一份
    /// 静默跳过，用户以为那份照常保存了。
    notified_unreadable_saves: Vec<UnreadableSave>,
    pending_practice_save: Option<i64>,
    /// 文章跟打进度的延迟保存截止时间。
    pending_article_save: Option<i64>,
}

impl App {
    pub fn base(&self) -> &BaseState {
        &self.boot.base
    }

    /// 从设置重建快捷键表（改绑或载入设置后调用）。
    pub fn refresh_shortcuts(&mut self) {
        self.shortcuts = self.boot.settings.shortcut_map();
    }

    pub fn settings(&self) -> &SettingState {
        &self.boot.settings
    }

    /// 同步终端区域。
    ///
    /// 主循环每帧调用一次；测试与 `examples/shot` 在按键前显式设置，
    /// 保证「按键时算出的布局」与「实际渲染的布局」是同一个尺寸。
    ///
    /// 视口变化后滚动上限也跟着变：旧的 `stats_scroll` / `help_scroll` 可能
    /// 已经越界（窗口变高、内容一屏放得下）。这里立刻夹取，命中区、焦点
    /// 高亮与绘制才能继续读同一个偏移，而不是等下一次按键才纠正。
    pub fn set_viewport(&mut self, area: ratatui::layout::Rect) {
        if self.viewport == area {
            return;
        }
        self.viewport = area;
        self.clamp_page_scroll();
    }

    fn clamp_page_scroll(&mut self) {
        match self.screen {
            Screen::Stats => {
                let max = crate::ui::stats::max_scroll(self);
                self.stats_scroll = self.stats_scroll.min(max);
            }
            Screen::Help => {
                let max = crate::ui::help::max_scroll(self);
                self.help_scroll = self.help_scroll.min(max);
            }
            _ => {}
        }
    }

    /// 当前视口是否达到可交互下限（与渲染层「终端太小」判定同源）。
    pub fn interactive(&self) -> bool {
        self.viewport.width >= crate::ui::MIN_WIDTH && self.viewport.height >= crate::ui::MIN_HEIGHT
    }

    /// 是否处在进行中的键入练习里（单词练习会话或文章跟打）。
    ///
    /// 两者都独占整屏、按键直连键入引擎，所以「练习中的整屏帮助页」「键盘
    /// 焦点让位」「侧栏不画也不注册命中区」这些判断必须同时认这两种状态——
    /// 只认 `session` 时，文章跟打里按 `?` 打开的帮助页会被当普通页面，
    /// 画上侧栏、方向键被焦点导航吃掉，返回时还会跳到主页。
    pub fn in_typing_session(&self) -> bool {
        self.session.is_some() || self.article_practice.is_some()
    }

    pub fn theme(&self) -> crate::ui::Theme {
        let (spec, _) = self.boot.themes.resolve(&self.boot.settings.theme);
        crate::ui::Theme::from_spec(spec)
    }

    pub fn theme_label(&self) -> String {
        self.boot.themes.label(&self.boot.settings.theme)
    }

    pub fn toast(&mut self, level: NoticeLevel, message: impl Into<String>) {
        let message = message.into();
        // 运行期错误（保存失败、词库读取失败等）只以 Toast 出现，用户退出后
        // 就再也看不到；同步写进日志，反馈问题时才有现场。
        match level {
            NoticeLevel::Error => logging::error(&message),
            NoticeLevel::Warning => logging::warn(&message),
            NoticeLevel::Success | NoticeLevel::Info => logging::debug(&message),
        }
        let now = timer::now_ms();
        self.toasts.push(Toast {
            message,
            level,
            until: now + 3200,
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    pub fn current_toast(&self, now: i64) -> Option<&Toast> {
        self.toasts.iter().rev().find(|toast| toast.until > now)
    }

    // ── 启动与存档 ───────────────────────────────────────────────────────

    pub fn bootstrap(paths: Paths, cli: Cli) -> Result<Self> {
        // 显式重置不读缓存。正常启动先装载原词表，校正进度也要等读过断点。
        let mut boot = if cli.reset_practice {
            bootstrap::load(&paths, cli.dict.as_deref())?
        } else {
            let mut boot = bootstrap::load_unselected(&paths)?;
            if cli.dict.is_none()
                || boot
                    .store
                    .file_path(crate::store::PRACTICE_FILE_NAME)
                    .try_exists()
                    .unwrap_or(true)
            {
                boot.ensure_study_words()?;
            }
            boot
        };
        if let Some(mode) = cli.mode.as_deref() {
            boot.settings.word_practice_mode = cli::parse_mode(mode)?;
        }
        if let Some(theme) = cli.theme.as_deref() {
            boot.settings.theme = theme.to_string();
        }
        let seed = cli.seed.unwrap_or_else(rng::random_seed);
        // 随机种子决定洗牌、选择题与随机复习的顺序，而 TUI 缺省随机、不显示
        // 在界面上：不落日志的话，帮助页「随机行为请附 --seed 值」根本没法
        // 执行（用户拿不到那个值）。显式 --seed 也照写一行，便于对照。
        logging::info(format!("随机种子: {seed}（复现时用 --seed {seed}）"));
        let store = boot.store.clone();
        let notices = std::mem::take(&mut boot.notices);
        let now = timer::now_ms();

        let mut app = Self {
            paths: Some(paths.clone()),
            boot,
            store,
            screen: Screen::Home,
            focus: None,
            last_content_focus: None,
            viewport: ratatui::layout::Rect::new(0, 0, 80, 24),
            session: None,
            typing: TypingEngine::new(),
            stat: PracticeState::default(),
            rng: rng::seeded(seed),
            seed,
            toasts: Vec::new(),
            quit: false,
            dict_cursor: 0,
            settings_cursor: 0,
            adv_fsrs_cursor: 0,
            edit: None,
            confirm: None,
            summary: None,
            identify_select: None,
            stats_scroll: 0,
            stats_by_dict: false,
            stats_month: {
                let today = chrono::Local::now().date_naive();
                (today.year(), today.month())
            },
            stats_day: chrono::Local::now().date_naive(),
            help_tab: HelpTab::default(),
            help_scroll: 0,
            typing_button: None,
            show_toolbar: true,
            show_panel: false,
            show_meta: true,
            shortcuts: ShortcutMap::default(),
            shortcut_cursor: 0,
            shortcut_capturing: false,
            mode_picker: None,
            word_test: None,
            word_test_spend: 0,
            practice_stats: PracticeStats::Unrecorded,
            words_cursor: 0,
            words_filter: String::new(),
            words_search_focus: false,
            words_marked: Vec::new(),
            words_sort: crate::domain::wordbook::SortOrder::Normal,
            words_cache: RefCell::new(WordsFilterCache::default()),
            stats_cache: RefCell::new(StatsCache::default()),
            words_rev: 0,
            word_edit: None,
            article_books: Vec::new(),
            article_list: Vec::new(),
            article_book_cursor: 0,
            article_cursor: 0,
            article_pane_left: true,
            article_practice: None,
            article_resume: None,
            flow_store: Default::default(),
            flow_cursor: 0,
            flow_editing: false,
            flow_node_cursor: 0,
            flow_step_cursor: 0,
            group_picker: None,
            collect_picker: None,
            task_preview: None,
            today_spend: 0,
            today_new: 0,
            today_review: 0,
            today_wrong: 0,
            fatal: None,
            last_activity: now,
            last_timer_tick: now,
            saved_practice_resumable: false,
            practice_unreadable: None,
            article_unreadable: None,
            flows_unreadable: None,
            notified_unreadable_saves: Vec::new(),
            pending_practice_save: None,
            pending_article_save: None,
        };

        app.refresh_shortcuts();
        {
            let loaded = app.store.load_flows();
            // notice() 要借用整个 Loaded，先取出来再移动 value。
            let unreadable_notice = if matches!(&loaded.status, LoadStatus::Unreadable(_)) {
                loaded.notice()
            } else {
                None
            };
            app.flow_store = loaded.value;
            match &loaded.status {
                LoadStatus::Corrupt(reason) => app.toast(
                    NoticeLevel::Warning,
                    format!("流程存档已损坏，已隔离并恢复默认值: {reason}"),
                ),
                // 读不到不是损坏：不隔离、不删除，本次运行不保存流程。
                LoadStatus::Unreadable(reason) => {
                    app.flows_unreadable = Some(reason.clone());
                    if let Some(notice) = unreadable_notice {
                        app.toast(NoticeLevel::Warning, notice);
                    }
                }
                _ => {}
            }
        }
        for notice in notices {
            app.toast(NoticeLevel::Warning, notice);
        }
        let (_, theme_fallback) = app.boot.themes.resolve(&app.boot.settings.theme);
        if theme_fallback {
            app.toast(
                NoticeLevel::Warning,
                format!("主题 {} 不存在，已回退到深色", app.boot.settings.theme),
            );
        }

        // 两份断点缓存的处理分两条路：
        // - 正常启动：读入内容（主页「上次任务」、文章列表「上次第 N 句」都靠它），
        //   读不出来的缓存本次运行只读，保存 / 删除入口据此跳过。
        // - `--reset-practice`：只探测可读性、不读内容——读入会把损坏的缓存先
        //   隔离成 `.corrupt-*` 副本，而这条启动参数的用途是「复现问题时清干净」，
        //   多留一份副本与它相反；但探测仍要做，否则读不到的文件会被当成
        //   「没有断点」，清空与保存照常执行、把好档覆盖掉。
        //
        // 启动固定在主页：断点缓存只作为「继续」入口的数据源，由用户按键
        // （主页 Enter / 文章列表 Enter）触发恢复。早期实现会在启动时直接
        // 恢复练习或文章跟打，初始画面取决于磁盘上残留了哪个缓存：单词练习
        // 可能停在默写子步骤（大字全是占位框），两份缓存同时存在时还会叠成
        // 「单词会话 + 文章练习」的非法状态，按 Esc 后没有任何页面能画出来。
        if cli.reset_practice {
            app.probe_unreadable_caches();
            // 两个练习的断点都清：启动参数的用途是「复现问题时清干净」。
            // 读不出来的缓存不会被删，提示要说清「没清」而不是「已清空」。
            if app.clear_practice_cache() {
                app.toast(NoticeLevel::Success, "已清空练习进度");
            } else {
                app.toast(
                    NoticeLevel::Warning,
                    "练习进度未清空：缓存读不出来，已保留原文件",
                );
            }
        } else {
            app.refresh_article_resume();
            app.refresh_practice_resume();
            app.switch_study_dict(DictSelection::Startup(cli.dict.as_deref()))?;
        }

        // 光标先落到当前学习词典：词库页第一行是内置词典「收藏」，
        // 停在 0 时任何「先取 dict_cursor 再操作」的路径都会指向收藏。
        app.dict_cursor = app.dict_entry_of_study().unwrap_or(0);
        app.refresh_stats();
        app.refresh_task_preview();
        // 首帧就选中主页主按钮：否则「初次打开」没有任何高亮，方向键的
        // 落点只能靠试。身份与几何解耦，此时 viewport 还是默认值也无妨。
        app.focus_default();
        Ok(app)
    }

    /// 读单词断点缓存：顺带弹出读不出来的提示，并刷新
    /// [`App::has_saved_practice`] 的结论。
    ///
    /// 读缓存只有这一处：启动刷新（`refresh_practice_resume`）与恢复流程
    /// 共用。提示因此在启动时弹一次；恢复流程里再读时若仍读不出来，也会
    /// 补一次（文件在同一次运行内被外部改坏的边角情况）。
    fn load_practice_cache(
        &mut self,
        original: Option<&BaseState>,
    ) -> Option<PracticeCacheCompact> {
        let loaded = self.store.load_practice();
        if let LoadStatus::Unreadable(reason) = &loaded.status {
            // 只弹一次：这个函数在启动与恢复流程里都会调用，而读不出来的
            // 状态在本次运行内是持续的。
            if self.practice_unreadable.is_none() {
                self.practice_unreadable = Some(reason.clone());
                if let Some(notice) = loaded.cache_notice() {
                    self.toast(NoticeLevel::Warning, notice);
                }
            }
        } else if let Some(notice) = loaded.cache_notice() {
            self.toast(NoticeLevel::Warning, notice);
        }
        // 能反序列化不等于能恢复：`{"val":{}}` 会得到 Some(默认值)，但
        // `cache_from_compact` 必然拒绝它。主页据此显示「上次任务」，按
        // Enter 却静默新建，正是本次修复要消掉的幽灵断点。
        //
        // 读不出来的缓存同样不算「上次任务」：文件还在，但内容不可知。
        let owner = original.unwrap_or(&self.boot.base).study_dict();
        let cache = loaded
            .value
            .filter(PracticeCacheCompact::has_restorable_content);
        let cache = cache.filter(|cache| {
            if owner.is_some_and(|dict| cache.belongs_to(dict)) {
                return self.practice_unreadable.is_none();
            }
            // 词典版本过高时只有默认数据，不能把无法核对的断点当成过期断点覆盖。
            if self.boot.readonly_dict {
                self.practice_unreadable = Some("词典只读，无法核对断点归属".into());
            }
            false
        });
        self.saved_practice_resumable = cache.is_some();
        cache
    }

    /// 读一次单词断点缓存，刷新 [`App::has_saved_practice`] 的结论。
    ///
    /// 启动时调用一次；运行期切换词库也可能经
    /// `Bootstrapped::normalize_study_progress` 删掉 `practice-word.json`，
    /// 切换成功后再调一次，主页才不会挂着已经不存在的「上次任务」。
    fn refresh_practice_resume(&mut self) {
        let _ = self.load_practice_cache(None);
    }

    /// `--reset-practice` 的探测：只判断两份缓存读不读得出来，不读内容。
    ///
    /// 这条分支不能走 `load_practice_cache`：那会把损坏的缓存先隔离成副本，
    /// 而 `--reset-practice` 的用途是「从干净状态开始」，多留一份 `.corrupt-*`
    /// 与它相反（损坏内容本来就要被删掉）。读不出来的仍要记下来，否则保存
    /// 入口会把「没有断点」当真，照常写默认值把好档覆盖掉。
    fn probe_unreadable_caches(&mut self) {
        if let Some(reason) = self
            .store
            .cache_read_error(crate::store::PRACTICE_FILE_NAME)
        {
            self.practice_unreadable = Some(reason);
        }
        if let Some(reason) = self
            .store
            .cache_read_error(crate::store::PRACTICE_ARTICLE_FILE_NAME)
        {
            self.article_unreadable = Some(reason);
        }
    }

    /// 用已读出的断点缓存恢复练习会话。
    ///
    /// 返回是否恢复成功——主页按 Enter（启动后第一次，或在同一次运行内）
    /// 用它决定是接着练还是重新生成任务。
    fn restore_practice_from_cache(&mut self, compact: &PracticeCacheCompact) -> bool {
        let Some(dict) = self.boot.base.study_dict() else {
            return false;
        };
        let Some(cache) = cache_from_compact(compact, &dict.words) else {
            return false;
        };
        let flow = match self.flow_store.flows.get(&cache.session_snapshot.flow_id) {
            Some(stored) => stored.config.clone(),
            None => get_flow_config(&cache.session_snapshot.flow_id),
        };
        let mode = flow.mode;
        let mut all_words = dict.words.clone();
        let mut session = PracticeSession::with_flow(mode, flow);
        shuffle(&mut self.rng, &mut all_words);
        session.all_words = all_words;
        if !session.apply_cache(&cache, &mut self.rng, &mut self.stat, timer::now_ms()) {
            return false;
        }
        self.session = Some(session);
        self.set_screen(Screen::Practice);
        self.typing.reset();
        // 恢复的是上一轮的统计快照，本轮尚未落盘——与新开一轮同理。
        self.practice_stats = PracticeStats::Unrecorded;
        // 上游打开练习页时单词 watch 立即触发 NewWord 朗读；续练同理。
        self.auto_pronounce_current_word();
        true
    }

    /// 尝试接着上次的练习继续。
    ///
    /// 模式必须与断点里的一致——用「复习」模式去续「学习」模式的进度
    /// 会让流程的阶段对不上。这种情况不恢复，交给调用方新建任务。
    fn try_resume_saved_practice(&mut self, mode: WordPracticeMode) -> bool {
        if !self.has_saved_practice() {
            return false;
        }
        // 先看一眼断点里的模式，对不上就别费劲恢复。
        let Some(compact) = self.load_practice_cache(None) else {
            return false;
        };
        let Some(dict) = self.boot.base.study_dict() else {
            return false;
        };
        let Some(cache) = cache_from_compact(&compact, &dict.words) else {
            return false;
        };
        let flow = match self.flow_store.flows.get(&cache.session_snapshot.flow_id) {
            Some(stored) => stored.config.clone(),
            None => get_flow_config(&cache.session_snapshot.flow_id),
        };
        if flow.mode != mode {
            return false;
        }
        if !self.restore_practice_from_cache(&compact) {
            return false;
        }
        self.toast(NoticeLevel::Info, "已继续上次练习");
        true
    }

    pub fn save_dict_now(&mut self) {
        if self.boot.readonly_dict {
            return;
        }
        if let Err(err) = self.persist_dict() {
            self.toast(NoticeLevel::Error, format!("保存词典失败: {err}"));
        }
    }

    fn persist_dict(&mut self) -> Result<()> {
        anyhow::ensure!(!self.boot.readonly_dict, "词典只读，已保留练习断点");
        self.store.save_dict(&self.boot.base)?;
        if self.practice_stats == PracticeStats::PendingSave {
            self.practice_stats = PracticeStats::Saved;
        }
        Ok(())
    }

    fn has_pending_practice_stats(&self) -> bool {
        match self.practice_stats {
            PracticeStats::Unrecorded => self.stat.start_date != 0 || self.has_saved_practice(),
            PracticeStats::PendingSave => true,
            PracticeStats::Saved => false,
        }
    }

    /// 装载目标词表的错误交给调用方。保存旧进度失败时，启动和交互都留在原词典。
    fn switch_study_dict(&mut self, selection: DictSelection<'_>) -> Result<()> {
        let id = match selection {
            DictSelection::Startup(id) => id,
            DictSelection::Interactive(id) => Some(id),
        };
        let previous = self.boot.base.study_dict_index();
        let recorded = self.practice_stats;
        let pending = self.practice_unreadable.is_some() || self.has_pending_practice_stats();
        // 常规启动无需切换或校正时，避免为回滚复制整份词表与复习卡片。
        let needs_repair = |dict: &Dict| !dict.system && dict.needs_progress_repair();
        let may_change = id.is_some() || self.boot.study_dict().is_some_and(needs_repair);
        let original = (pending && may_change).then(|| self.boot.base.clone());
        if let Some(id) = id {
            match self.boot.base.system_dict_index(id) {
                Some(index) => self.boot.base.set_study_index(index),
                None => self.boot.select_resource(id)?,
            }
        }
        let changed = previous != self.boot.base.study_dict_index();
        let repaired = self.boot.study_dict().is_some_and(needs_repair);
        let Some(original) = original.filter(|_| changed || repaired) else {
            self.boot.normalize_study_progress();
            if id.is_some() {
                self.refresh_practice_resume();
            }
            if matches!(selection, DictSelection::Interactive(_)) {
                self.save_dict_now();
            }
            return Ok(());
        };
        // 此处只校正内存。重选同一词典时也要用更新前的词表校验旧断点。
        if repaired && let Some(dict) = self.boot.base.study_dict_mut() {
            dict.normalize_progress();
        }
        let result = if let Some(reason) = &self.practice_unreadable {
            Err(anyhow::anyhow!("无法读取原词典的练习断点：{reason}"))
        } else {
            self.flush_practice_stats(Some(&original))
                .and_then(|()| self.store.remove_practice())
        };
        if let Err(err) = result {
            let wrote_stats = self.practice_stats == PracticeStats::Saved;
            self.boot.base = original;
            self.practice_stats = recorded;
            if wrote_stats && recorded != PracticeStats::Saved {
                if let Err(rollback) = self.persist_dict() {
                    logging::error(format!("恢复原词典存档失败: {rollback:#}"));
                }
                self.refresh_practice_resume();
            }
            if matches!(selection, DictSelection::Interactive(_)) {
                return Err(err);
            }
            let message = format!("无法处理上次练习，已保留原词典和断点：{err}");
            logging::warn(&message);
            self.toast(NoticeLevel::Warning, message);
            return Ok(());
        }
        self.stat = PracticeState::default();
        self.practice_stats = PracticeStats::Unrecorded;
        self.pending_practice_save = None;
        self.saved_practice_resumable = false;
        self.refresh_stats();
        Ok(())
    }

    pub fn save_settings_now(&mut self) {
        if self.boot.readonly_settings {
            return;
        }
        self.refresh_shortcuts();
        if let Err(err) = self.store.save_settings(&self.boot.settings) {
            self.toast(NoticeLevel::Error, format!("保存设置失败: {err}"));
        }
    }

    /// 本次运行内读不出来的存档：保存 / 删除入口跳过，并只提示一次。
    ///
    /// 读不到 ≠ 内容坏了——写回默认值会把好档覆盖成默认档，隔离还会把它
    /// 改名移走。跳过写入、保留原文件，等用户关掉占用它的程序后重启。
    fn skip_unreadable_save(&mut self, save: UnreadableSave) -> bool {
        let reason = match save {
            UnreadableSave::PracticeWord => self.practice_unreadable.clone(),
            UnreadableSave::ArticlePractice => self.article_unreadable.clone(),
            UnreadableSave::Flows => self.flows_unreadable.clone(),
        };
        let Some(reason) = reason else {
            return false;
        };
        if !self.notified_unreadable_saves.contains(&save) {
            self.notified_unreadable_saves.push(save);
            self.toast(
                NoticeLevel::Warning,
                format!(
                    "{} 本次读不出来（{reason}），本次运行不会写入或删除它；请关闭占用它的程序后重启",
                    save.file_name()
                ),
            );
        }
        true
    }

    pub fn save_practice_now(&mut self) {
        if self.summary.is_some() {
            return;
        }
        if self.skip_unreadable_save(UnreadableSave::PracticeWord) {
            self.pending_practice_save = None;
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let mut cache = session.build_cache();
        cache.stat_store_data = self.stat.clone();
        let mut compact = cache_to_compact(&cache);
        if let Some(dict) = self.boot.study_dict() {
            compact.tui_dict_id = dict.identity_list().into_iter().next();
            compact.tui_practice_generation = dict.tui_practice_generation;
        }
        match self.store.save_practice(Some(&compact)) {
            Ok(()) => self.saved_practice_resumable = true,
            Err(err) => self.toast(NoticeLevel::Error, format!("保存练习进度失败: {err}")),
        }
        self.pending_practice_save = None;
    }

    /// 清空练习断点：单词练习与文章跟打两个缓存都清。
    ///
    /// 「清空当前练习进度」与 `--reset-practice` 共用此函数——两者的用途
    /// 都是「从干净状态开始」，留着半个文章的跟打进度没意义。
    ///
    /// 返回是否**真的**清干净了：读不出来的缓存不删（文件还在，内容只是本次
    /// 读不到，删了等于替用户丢弃好档），删除失败时原文件也还在。调用方据此
    /// 决定提示「已清空」还是「没清掉」，而不是一律报成功。
    pub fn clear_practice_cache(&mut self) -> bool {
        let mut cleared = true;
        // 读不出来的缓存不能删：保留原文件，只清内存里的结论。
        if self.skip_unreadable_save(UnreadableSave::PracticeWord) {
            self.saved_practice_resumable = false;
            cleared = false;
        } else {
            match self.store.remove_practice() {
                Ok(_) => self.saved_practice_resumable = false,
                // 删除失败时文件还在，别把内存里的结论改成「没有断点」：
                // 否则界面显示「今日任务」，重启后又冒出「上次任务」。
                Err(err) => {
                    logging::error(format!("清空单词练习缓存失败: {err}"));
                    cleared = false;
                }
            }
        }
        if self.skip_unreadable_save(UnreadableSave::ArticlePractice) {
            cleared = false;
        } else if let Err(err) = self.store.remove_practice_article() {
            logging::error(format!("清空文章练习缓存失败: {err}"));
            cleared = false;
        }
        self.pending_practice_save = None;
        self.pending_article_save = None;
        self.article_resume = None;
        cleared
    }

    /// 清除所有数据：`dict.json` 与 `setting.json` 都回到默认值，并删掉断点缓存。
    ///
    /// 对齐上游 `dataSyncPersistence.clear()`——它把 base store 与 setting store 一起
    /// `setState(getDefault*())` 并清空练习缓存，即「恢复出厂」。因此学习记录、统计、
    /// FSRS 卡片、错词/收藏/已掌握、词典选择、主题与全部设置都会归零。
    ///
    /// 存档版本高于程序支持版本时是只读的（`readonly_*`），此时不清也不落盘，
    /// 否则会在界面上报「清除成功」而重启后数据原样回来。
    ///
    /// 读不出来的断点缓存不会被删（见 `clear_practice_cache`），提示按实际结果
    /// 分流——和「清空当前练习进度」同一条口径，不能一边说「未清空」、另一边
    /// 报「清除成功」。
    pub fn clear_all_data(&mut self) {
        if self.boot.readonly_dict || self.boot.readonly_settings {
            self.toast(NoticeLevel::Error, "存档版本高于当前程序，只读模式无法清除");
            return;
        }
        let cleared = self.clear_practice_cache();
        self.article_practice = None;
        self.session = None;
        self.typing = TypingEngine::new();
        self.stat = PracticeState::default();
        self.practice_stats = PracticeStats::Unrecorded;
        self.summary = None;
        self.identify_select = None;
        self.stats_scroll = 0;
        self.dict_cursor = 0;

        self.boot.base = BaseState::default();
        // 上游 clear() 会把 load 置 true 再落盘，这里保持一致。
        self.boot.base.load = true;
        self.boot.settings = SettingState::default();

        // 默认状态没有学习词典（study_index = -1），按全新安装的路径重新选一本。
        if let Err(err) = self.boot.ensure_study_dict() {
            self.fatal = Some(format!("加载词库失败: {err}"));
        }
        // 整份 BaseState 被换掉了：当前词典的词表（内容 / 顺序 / 词数）都变了，
        // `ensure_study_dict` 还会按 id 从词条文件重新载入一本词表——排序方式
        // 跟过滤缓存都要跟着复位（理由见 `reset_words_sort`）。
        self.touch_words();
        self.reset_words_sort();
        self.dict_cursor = self.dict_entry_of_study().unwrap_or(0);
        self.save_dict_now();
        self.save_settings_now();
        self.refresh_stats();
        self.refresh_task_preview();
        if cleared {
            self.toast(
                NoticeLevel::Success,
                crate::domain::i18n::tr("clear_success"),
            );
        } else {
            self.toast(
                NoticeLevel::Warning,
                "已清除学习数据，但练习缓存读不出来，已保留原文件；请关闭占用它的程序后重试",
            );
        }
    }

    fn schedule_practice_save(&mut self) {
        self.pending_practice_save = Some(timer::now_ms() + 500);
    }

    fn save_all(&mut self) {
        self.save_dict_now();
        self.save_settings_now();
        if self.session.is_some() && self.summary.is_none() {
            self.save_practice_now();
        }
        // 文章跟打同理：退出程序时把当前句的进度写进缓存。
        if self.article_practice.is_some() {
            self.save_article_practice_now();
        }
    }

    // ── 统计 / 任务预览 ──────────────────────────────────────────────────

    /// 是否有**可恢复**的单词练习进度（断点缓存版本可读且内容非空）。
    ///
    /// 主页据此把「今日任务」改成「上次任务」——对齐上游 `words.vue` 的
    /// `isSaveData`。只看文件在不在会把版本不受支持 / 已损坏的缓存也算成
    /// 断点：主页一直显示「上次任务」，按 Enter 却静默新建。结论由
    /// `load_practice_cache` 在启动与恢复流程里更新，渲染路径上不碰磁盘。
    pub fn has_saved_practice(&self) -> bool {
        // 读不出来的缓存文件还在，但内容不可知，不能谎称可恢复。
        self.practice_unreadable.is_none() && self.saved_practice_resumable
    }

    /// 是否有未完成的文章跟打进度。
    ///
    /// 不能只看文件是否存在：读不出来的缓存（被同步盘 / 杀毒软件占用）
    /// 既不能恢复也不能在本次运行内改写，必须返回 false。
    pub fn has_saved_article_practice(&self) -> bool {
        self.article_unreadable.is_none() && self.store.practice_article_exists()
    }

    /// 按日聚合（跨词典一份 + 每本词典各一份），按数据指纹缓存。
    ///
    /// 主页与统计页一帧里会问好几次（累计、本周七天、有记录的日子、最近 14 天、
    /// 每本词典累计、选中日明细），每次都要把全部统计记录遍历一遍；这里按
    /// [`DailyAggregate::fingerprint`] 缓存，键不变就复用。
    pub fn daily_aggregate(&self) -> Rc<DailyAggregate> {
        let key = DailyAggregate::fingerprint(&self.boot.base);
        {
            let cache = self.stats_cache.borrow();
            if cache.is_valid(key) {
                return cache.aggregate();
            }
        }
        let aggregate = DailyAggregate::build(&self.boot.base);
        self.stats_cache.borrow_mut().store(key, aggregate);
        self.stats_cache.borrow().aggregate()
    }

    /// 按日聚合被真正重算的次数（回归测试用：一帧最多一次）。
    ///
    /// 只给 `tests/stats_cache.rs` 数调用次数用，不是给业务调用的接口。
    #[doc(hidden)]
    pub fn stats_computations(&self) -> u64 {
        self.stats_cache.borrow().computations()
    }

    pub fn refresh_stats(&mut self) {
        let today = chrono::Local::now().date_naive();
        // 复用按日聚合：跨天会话的计数只归开始日，避免重复累计。
        let totals = self
            .daily_aggregate()
            .all
            .get(&today)
            .copied()
            .unwrap_or_default();
        self.today_spend = totals.spend;
        self.today_new = totals.new_words;
        self.today_review = totals.review;
        self.today_wrong = totals.wrong;
        if self.session.is_some() && self.summary.is_none() {
            self.today_spend += self.stat.spend;
        }
    }

    pub fn refresh_task_preview(&mut self) {
        if self.boot.base.study_dict().is_none() {
            self.task_preview = None;
            return;
        }
        let result = create_study_task(&self.boot.base, &self.boot.settings, &mut self.rng);
        self.task_preview = Some((
            result.task_words.new.len(),
            result.task_words.review.len(),
            result.due_review_count,
        ));
    }

    /// 今日任务的词表（不建会话）。
    ///
    /// 单词测试模式要用它取复习词——它不经过练习会话，所以不能从
    /// `self.session` 里拿。
    fn today_task_words(&mut self) -> Option<TaskWords> {
        self.boot.base.study_dict()?;
        Some(create_study_task(&self.boot.base, &self.boot.settings, &mut self.rng).task_words)
    }

    pub fn study_progress(&self) -> u32 {
        self.boot.base.study_progress()
    }

    // ── 练习启动 ─────────────────────────────────────────────────────────

    pub fn start_practice(&mut self) {
        self.start_practice_with_mode(self.boot.settings.word_practice_mode);
    }

    /// 自由练习：不修改 setting，只以 Free 流程启动一次。
    pub fn start_free_practice(&mut self) {
        self.start_practice_with_mode(WordPracticeMode::Free);
    }

    pub fn start_practice_with_mode(&mut self, mode: WordPracticeMode) {
        if self.boot.base.study_dict().is_none() {
            self.toast(NoticeLevel::Warning, crate::domain::i18n::tr("no_assets"));
            return;
        }
        // 自定义流程模式需要一个已启用的自建流程（对齐上游的同样提示）
        if mode == WordPracticeMode::Custom && self.flow_store.active().is_none() {
            self.toast(NoticeLevel::Warning, "请先在流程页创建并启用一个自定义流程");
            return;
        }
        // 单词测试模式走 4 选 1 的答题流程，不进入键入练习
        if crate::domain::constants::is_words_test_mode(mode) {
            self.start_word_test(mode);
            return;
        }
        // 有未完成的断点时接着练，而不是重新生成任务。
        //
        // 对齐上游 `words.vue` 的 `systemPractice()`——它只在自由模式下
        // `resetCache=true`，其余模式把现存的 `practiceData` 传给练习页，
        // 练习页优先 `applyPracticeCache`。早期实现总是新建任务，用户
        // 中途退出再按 Enter 就会丢掉已练的部分，从头再来一遍。
        //
        // 自由练习例外：上游的「自由练习」按钮走 `resetCache=true`，
        // 明确要开一轮新的，不接着上次的断点。
        if mode != WordPracticeMode::Free && self.try_resume_saved_practice(mode) {
            return;
        }
        let task = if mode == WordPracticeMode::Shuffle {
            create_shuffle_task(&self.boot.base, &self.boot.settings, None, &mut self.rng)
        } else {
            create_study_task(&self.boot.base, &self.boot.settings, &mut self.rng).task_words
        };
        if task.is_empty() {
            self.toast(
                NoticeLevel::Warning,
                crate::domain::i18n::tr("no_words_to_study"),
            );
            return;
        }
        self.begin_session_with_task(task, mode);
    }

    pub fn begin_session_with_task(&mut self, task: TaskWords, mode: WordPracticeMode) {
        let Some(dict) = self.boot.base.study_dict() else {
            return;
        };
        let mut all_words = dict.words.clone();
        shuffle(&mut self.rng, &mut all_words);
        let mut session = PracticeSession::with_flow(mode, self.active_flow(mode));
        session.all_words = all_words;

        // 开新一轮 = 上一轮的断点缓存被丢弃：先把上一轮的统计落盘，
        // 否则中途退出的那部分学习时长会跟着缓存一起消失。
        // 对齐上游 `words.vue` 的 `resetCacheData`。
        //
        // 中途退出练习后 `session` 已经是 `None`，但统计仍等着落盘。
        if let Err(err) = self.flush_practice_stats(None) {
            self.toast(NoticeLevel::Error, format!("无法保存上一轮练习：{err}"));
            return;
        }

        self.stat = PracticeState::default();
        session.initialize_task(task, &mut self.rng, &mut self.stat, timer::now_ms());
        self.session = Some(session);
        self.set_screen(Screen::Practice);
        self.summary = None;
        self.identify_select = None;
        // 新的一轮：统计还没落盘。
        self.practice_stats = PracticeStats::Unrecorded;
        self.typing = TypingEngine::new();
        self.last_activity = timer::now_ms();
        self.last_timer_tick = timer::now_ms();
        self.after_advance();
        // `initialize_task` 里已经 `refresh()` 过一次，`after_advance` 这次看不到
        // `word_changed`；首词要显式朗读（上游进入练习页时 NewWord 也会立即播放）。
        self.auto_pronounce_current_word();
        self.save_practice_now();
        self.refresh_stats();
    }

    /// 退出练习页。
    ///
    /// 中途退出**不**把统计写进词典——断点缓存里还留着本轮的
    /// `stat_store_data`，下次启动能接着练。统计是在缓存被丢弃时才落盘
    /// （见 `flush_practice_stats` 的调用点），与上游
    /// `words.vue` 的 `resetCacheData` 同一时机。
    pub fn leave_practice(&mut self) {
        if self.summary.is_none() {
            self.save_practice_now();
            self.save_dict_now();
        }
        self.session = None;
        self.summary = None;
        self.set_screen(Screen::Home);
        self.typing = TypingEngine::new();
        self.refresh_task_preview();
        self.refresh_stats();
        // 练习页 `Ctrl+C` 直接调用这里（不经过 `apply_action` 的切屏分支），
        // 回主页后同样要选中主按钮，否则「刚退出练习」的界面又没有任何高亮。
        self.focus_home_default();
    }

    /// 把本轮练习的统计落进词典。
    ///
    /// 调用时机是「断点缓存被丢弃」：开新一轮练习、清空练习进度、切换词典。
    /// 切换时传入原存档，按切换前的词表和 book_list 下标核对归属。
    fn flush_practice_stats(&mut self, original: Option<&BaseState>) -> Result<()> {
        if !self.has_pending_practice_stats() {
            return Ok(());
        }
        if self.practice_stats == PracticeStats::PendingSave {
            return self.persist_dict();
        }
        // 重启后尚未续练，或者其间练过文章时，单词统计只在断点里。
        let mut stat = if self.stat.start_date == 0 {
            self.load_practice_cache(original)
                .and_then(|cache| cache.stat_store_data)
                .ok_or_else(|| anyhow::anyhow!("无法恢复原词典的练习统计"))?
        } else {
            self.stat.clone()
        };
        let now = timer::now_ms();
        // 中途退出后计时已停止，不能把停留在主页和词库页的时间算进上一轮。
        if self.session.is_some() {
            crate::domain::timer::close_open_segment(&mut stat, now);
        }
        let (segments, spend) =
            crate::domain::timer::normalize_practice_timer(&stat.segments, stat.spend, now);
        stat.segments = segments;
        stat.spend = spend;
        let index = original
            .unwrap_or(&self.boot.base)
            .study_dict_index()
            .ok_or_else(|| anyhow::anyhow!("找不到原词典"))?;
        let dict = &mut self.boot.base.word.book_list[index];
        let len = dict.statistics.len();
        let generation = dict.tui_practice_generation;
        crate::domain::statistics::flush_stat_to_store(dict, &stat);
        if self.practice_unreadable.is_none() {
            dict.advance_practice_generation();
        }
        // 统计与版本同一次落盘。失败时回退追加的记录，允许原断点安全重试。
        if let Err(err) = self.persist_dict() {
            let dict = &mut self.boot.base.word.book_list[index];
            dict.statistics.truncate(len);
            dict.tui_practice_generation = generation;
            return Err(err);
        }
        self.practice_stats = PracticeStats::Saved;
        self.saved_practice_resumable = false;
        Ok(())
    }

    fn after_advance(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let (word_changed, phase_changed) = session.refresh();
        // 阶段与存档里的 `statStoreData.stage` 保持一致（上游同名字段）
        self.stat.stage = session.stage();
        let reset_word = std::mem::take(&mut session.reset_word);
        // 键入引擎里的输入属于「上一个 (单词, 阶段)」，任一变化都必须丢弃：
        // - 进入组内巩固 / 错词巩固时组头可能仍是同一个单词（单词键不变）；
        // - 切换步骤时新词表可能恰好以刚练完的单词开头（同样是单词键不变）；
        // 残留的输入会让当前单词再也无法完成，练习卡在巩固阶段。
        if word_changed || phase_changed || reset_word {
            self.typing.reset();
        }
        session.update_question(&mut self.rng);
        self.identify_select = None;
        let complete = session.complete;
        if complete {
            self.finish_session();
        }
        // 新词出现（含同词重置）时自动朗读，对齐上游 NewWord / ResetSameWord
        // 触发；默写阶段由 `PracticeSession::auto_pronounce_word` 过滤。
        if !complete && (word_changed || reset_word) {
            self.auto_pronounce_current_word();
        }
        // 结算已经删掉本轮断点：不能再排一次防抖保存，否则 500ms 后
        // `save_practice_now` 会把刚删掉的缓存重新写回来。
        if !complete {
            self.schedule_practice_save();
        }
    }

    /// 空闲自动暂停后，用户一有输入就恢复计时（对齐上游 `usePracticeIdleTimer`）。
    ///
    /// 只有「因空闲自动暂停」才会自动恢复；手动暂停（`Ctrl+,`）保持暂停。
    fn resume_after_idle(&mut self) {
        if self.screen != Screen::Practice || self.session.is_none() {
            return;
        }
        if !self.stat.timer_paused {
            return;
        }
        if self.stat.timer_pause_reason.as_deref() != Some("auto_idle") {
            return;
        }
        timer::resume(&mut self.stat, timer::now_ms());
        self.toast(
            NoticeLevel::Success,
            crate::domain::i18n::tr("timer_resume"),
        );
    }

    fn finish_session(&mut self) {
        if self.summary.is_some() {
            return;
        }
        let now = timer::now_ms();
        let Some(session) = self.session.as_mut() else {
            return;
        };
        session.settle(
            &mut self.boot.base,
            &self.boot.settings,
            &mut self.stat,
            now,
        );
        // 读不出来的旧断点和本轮无关。保留它的版本，解锁后仍能恢复。
        if self.practice_unreadable.is_none()
            && let Some(dict) = self.boot.base.study_dict_mut()
        {
            dict.advance_practice_generation();
        }
        self.practice_stats = PracticeStats::PendingSave;
        let total = self.stat.total;
        let wrong = self.stat.wrong;
        let accuracy = if total == 0 {
            100
        } else {
            (((total.saturating_sub(wrong)) as f64 / total as f64) * 100.0).round() as u32
        };
        // 结算的进度三件套与主页、`tw task` 同源：分子夹在有效词数内、分母
        // 取有效词数（目录登记的 `length` 可能大于真实词数）。
        let progress = self
            .boot
            .base
            .study_dict()
            .map(|dict| dict.progress())
            .unwrap_or_default();
        // 错词 Top10：按本轮错误次数倒序
        let mut wrong_top: Vec<(String, i64)> = session
            .data
            .wrong_times_map
            .iter()
            .map(|(word, times)| (word.clone(), *times))
            .filter(|(_, times)| *times > 0)
            .collect();
        wrong_top.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
        wrong_top.truncate(10);
        // 本周记录：只算当前词典
        let week_days = self
            .boot
            .base
            .study_dict()
            .map(|dict| crate::ui::insights::week_days_for_dict(dict, crate::ui::insights::today()))
            .unwrap_or([None; 7]);
        self.summary = Some(SummaryData {
            kind: SummaryKind::Word,
            spend_ms: self.stat.spend,
            accuracy,
            new_words: self.stat.new_word_number,
            review: self.stat.review_word_number,
            wrong,
            last_learn_index: progress.learned,
            length: progress.total,
            complete: progress.complete,
            wrong_top,
            week_days,
            // 新结算的按钮焦点回到默认的「继续」。
            focus: SummaryButton::default(),
        });
        self.save_dict_now();
        // 只丢弃本轮单词练习的断点；文章跟打的缓存属于另一轮进度，
        // 结算单词练习时不能顺手删掉（显式清空走 `clear_practice_cache`）。
        self.pending_practice_save = None;
        // 即使旧文件被占用，词典中的版本也已经让它失效。
        self.saved_practice_resumable = false;
        if self.practice_stats == PracticeStats::Saved
            && !self.skip_unreadable_save(UnreadableSave::PracticeWord)
            && let Err(err) = self.store.remove_practice()
        {
            logging::error(format!("结算后清除练习缓存失败: {err}"));
        }
        self.refresh_stats();
        self.refresh_task_preview();
    }

    pub fn continue_after_summary(&mut self) {
        // 文章跟打没有「下一组」：结算里的继续 = 回到文章列表挑下一篇。
        if matches!(
            self.summary.as_ref().map(|item| &item.kind),
            Some(SummaryKind::Article { .. })
        ) {
            self.summary = None;
            self.return_to_articles();
            return;
        }
        let Some(session) = self.session.as_mut() else {
            self.leave_practice();
            return;
        };
        let was_complete = self
            .summary
            .as_ref()
            .map(|item| item.complete)
            .unwrap_or(false);
        let task = session.create_next_task(
            &mut self.boot.base,
            &self.boot.settings,
            &mut self.rng,
            was_complete,
        );
        if task.is_empty() {
            self.toast(
                NoticeLevel::Warning,
                crate::domain::i18n::tr("no_words_to_study"),
            );
            self.leave_practice();
            return;
        }
        let mode = self.boot.settings.word_practice_mode;
        self.begin_session_with_task(task, mode);
    }

    pub fn relearn_after_summary(&mut self) {
        // 文章跟打没有练习会话：「重学」= 重打同一篇，而不是重建单词会话
        // （无会话时 `leave_practice` 只会把用户送回主页）。
        if let Some(SummaryKind::Article { article_id, .. }) =
            self.summary.as_ref().map(|item| item.kind.clone())
        {
            self.summary = None;
            self.restart_article(article_id);
            return;
        }
        // 重学会先回退学习进度。旧结算尚未保存时，不能反复回退。
        if self.practice_stats == PracticeStats::PendingSave
            && let Err(err) = self.persist_dict()
        {
            self.toast(NoticeLevel::Error, format!("无法保存上一轮练习：{err}"));
            return;
        }
        let Some(session) = self.session.as_mut() else {
            self.leave_practice();
            return;
        };
        let task = session.create_repeat_task(&mut self.boot.base, &self.boot.settings, &self.stat);
        let mode = self.boot.settings.word_practice_mode;
        self.begin_session_with_task(task, mode);
    }

    /// 回到文章列表继续挑下一篇（保留书本与文章光标）。
    fn return_to_articles(&mut self) {
        self.pending_article_save = None;
        self.article_practice = None;
        self.refresh_article_resume();
        if self.article_list.is_empty() {
            // 列表没载入过（理论上到不了这里）：补一次加载再落地。
            self.open_articles();
        } else {
            self.set_screen(Screen::Articles);
        }
    }

    /// 从头重打同一篇文章。
    ///
    /// 文章列表还在内存里时按 id 找回那一篇；找不到（换了书 / 资源更新）
    /// 就回文章列表并提示，不拿别的文章硬套。
    fn restart_article(&mut self, article_id: i64) {
        self.pending_article_save = None;
        self.article_practice = None;
        // 清掉内存里的断点标记，保证从头开始而不是接着上次的句子。
        self.article_resume = None;
        match self
            .article_list
            .iter()
            .position(|article| article.id == article_id)
        {
            Some(index) => {
                self.article_cursor = index;
                self.start_article_practice(index);
            }
            None => {
                self.open_articles();
                self.toast(NoticeLevel::Warning, "这篇文章已不在当前书目的列表里");
            }
        }
    }

    // ── 键入 ─────────────────────────────────────────────────────────────

    fn typing_context_parts(&self) -> Option<(String, WordPracticeType, bool, bool)> {
        let session = self.session.as_ref()?;
        let word = session.current_word();
        if word.word.is_empty() {
            return None;
        }
        let view = session.view_state();
        Some((
            word.word,
            view.practice_type,
            view.is_word_masked,
            session.display.show_word_result,
        ))
    }

    fn typing_settings(&self) -> crate::domain::typing::TypingSettings {
        PracticeSession::typing_settings(&self.boot.settings)
    }

    fn handle_typing_key(&mut self, key: KeyInput) {
        let Some((target, practice_type, is_word_masked, show_word_result)) =
            self.typing_context_parts()
        else {
            return;
        };
        let settings = self.typing_settings();
        let ctx = TypingContext {
            target: &target,
            practice_type,
            is_word_masked,
            show_word_result,
            settings: &settings,
        };
        let now = timer::now_ms();
        let events = self.typing.handle_key(key, &ctx, now);
        self.handle_typing_events(events);
    }

    fn handle_typing_events(&mut self, events: Vec<TypingEvent>) {
        for event in events {
            match event {
                TypingEvent::Completed => {
                    crate::audio::play_correct(&self.boot.settings);
                    self.advance_word(true);
                }
                TypingEvent::Wrong => {
                    crate::audio::play_wrong(&self.boot.settings);
                    if let Some(session) = self.session.as_mut() {
                        session.on_type_wrong(&mut self.boot.base, &mut self.stat);
                    }
                    self.schedule_practice_save();
                }
                TypingEvent::ShowWordResult(value) => {
                    if let Some(session) = self.session.as_mut() {
                        session.display.show_word_result = value;
                    }
                }
                TypingEvent::Notice(notice) => {
                    let message = match notice {
                        TypingNotice::DeleteReinput => {
                            crate::domain::i18n::tr("press_delete_reinput")
                        }
                        TypingNotice::SpaceContinue => {
                            crate::domain::i18n::tr("press_space_continue")
                        }
                    };
                    self.toast(NoticeLevel::Info, message);
                }
                TypingEvent::ResetForRepeat => {
                    self.typing.reset();
                }
            }
        }
    }

    fn advance_word(&mut self, is_typing: bool) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let notices = session.next(
            &mut self.boot.base,
            &mut self.stat,
            &mut self.rng,
            is_typing,
        );
        self.handle_notices(notices);
        self.after_advance();
    }

    fn prev_word(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let notices = session.prev(&self.boot.base, &mut self.stat, &mut self.rng);
        self.handle_notices(notices);
        self.typing.reset();
        self.after_advance();
    }

    fn skip_step(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let notices = session.skip_step(&self.boot.base, &mut self.stat, &mut self.rng);
        self.handle_notices(notices);
        self.typing.reset();
        self.after_advance();
    }

    /// 跳到词表中的第 `index` 个词（点击词表侧栏）。
    fn goto_practice_word(&mut self, index: usize) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if index >= session.data.words.len() {
            return;
        }
        session.data.index = index;
        self.typing.reset();
        session.update_question(&mut self.rng);
        self.identify_select = None;
        self.after_advance();
    }

    fn skip_word(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let notices = session.skip(&mut self.boot.base, &mut self.stat, &mut self.rng);
        self.handle_notices(notices);
        self.typing.reset();
        self.after_advance();
    }

    fn handle_notices(&mut self, notices: Vec<Notice>) {
        for notice in notices {
            self.toast(notice.level, notice.message);
        }
    }

    // ── 自测操作 ─────────────────────────────────────────────────────────

    fn is_identify(&self) -> bool {
        self.session
            .as_ref()
            .map(|session| session.practice_type() == WordPracticeType::Identify)
            .unwrap_or(false)
    }

    fn identify_know(&mut self) -> bool {
        if !self.is_identify() {
            return false;
        }
        let word = self
            .session
            .as_ref()
            .map(|session| session.current_word())
            .unwrap_or_default();
        if let Some(session) = self.session.as_mut() {
            session.display.show_word_result = true;
            session.on_word_know(&mut self.boot.base);
        }
        self.typing.mark_correct(&word.word);
        self.schedule_practice_save();
        true
    }

    fn identify_unknown(&mut self) -> bool {
        if !self.is_identify() {
            return false;
        }
        if let Some(session) = self.session.as_mut() {
            session.display.show_word_result = true;
            session.on_type_wrong(&mut self.boot.base, &mut self.stat);
        }
        self.schedule_practice_save();
        true
    }

    fn identify_mastered(&mut self) -> bool {
        if !self.is_identify() {
            return false;
        }
        if let Some(session) = self.session.as_mut() {
            session.on_word_mastered(&mut self.boot.base);
        }
        self.typing.reset();
        self.advance_word(false);
        true
    }

    fn identify_choose(&mut self, index: usize) -> bool {
        if !self.is_identify() {
            return false;
        }
        let Some(word) = self.session.as_ref().map(|session| session.current_word()) else {
            return false;
        };
        let correct = self
            .session
            .as_ref()
            .and_then(|session| session.question())
            .map(|question| question.correct_index == index)
            .unwrap_or(false);
        let valid = self
            .session
            .as_ref()
            .and_then(|session| session.question())
            .map(|question| index < question.candidates.len())
            .unwrap_or(false);
        if !valid {
            return false;
        }
        self.identify_select = Some(index);
        if let Some(session) = self.session.as_mut() {
            session.display.show_word_result = true;
        }
        if correct {
            if let Some(session) = self.session.as_mut() {
                session.on_word_know(&mut self.boot.base);
            }
            self.typing.mark_correct(&word.word);
        } else if let Some(session) = self.session.as_mut() {
            session.on_type_wrong(&mut self.boot.base, &mut self.stat);
        }
        self.schedule_practice_save();
        true
    }

    // ── 练习内动作 ───────────────────────────────────────────────────────

    /// 简洁模式：同时隐藏工具栏与词表面板（上游 `toggleConciseMode`）。
    fn toggle_concise_mode(&mut self) {
        // 只要还有一块可见就进入简洁模式；两块都藏起来时恢复
        let next = !(self.show_toolbar || self.show_panel);
        self.show_toolbar = next;
        self.show_panel = next;
    }

    /// 当前词库每组的词数。
    fn words_per_group(&self) -> usize {
        self.boot
            .base
            .study_dict()
            .map(Dict::per_day)
            .unwrap_or(DEFAULT_PER_DAY)
            .max(1)
    }

    /// 当前学习到第几组（1 起）。
    ///
    /// 取「下一个未学词所在的组」：`last_learn_index` 是词典进度，`last_learn_index
    /// / per_day + 1` 就是该词落在第几组——刚好学完一组时指向下一组。
    ///
    /// 早期实现在这里加上了 `stat.new_word_number`（本轮任务的新词总数），
    /// 于是「重学本组」会把当前组算成下一组：正在学第 1 组时按 `Ctrl+Enter`
    /// 会跳到第 2 组的词。练习中的推进量不该影响「当前组」——词典进度要等到
    /// 结算（`settle`）才写回。
    ///
    /// 上游 `base.ts` 的 `currentGroup()` 用 `last % per == 0 ? last/per + 1 :
    /// last/per`，组号会随进度在两组之间来回跳（学到第 6 个词时组号从 2 退回
    /// 1）。TUI 取「下一组」这个单调口径，组号只增不减。
    ///
    /// 结果被夹在 `[1, total_groups()]` 内：词典学完时 `last_learn_index`
    /// 等于词数，算出来的组号会越过最后一组，弹层光标与「重学本组」都会
    /// 指向不存在的组。
    pub fn current_group(&self) -> usize {
        let per_day = self.words_per_group();
        let learned = self
            .boot
            .base
            .study_dict()
            .map(|dict| dict.last_learn_index)
            .unwrap_or(0);
        (learned / per_day + 1).clamp(1, self.total_groups())
    }

    /// 词库一共多少组。
    ///
    /// 词数取 `effective_length()`，与 `Dict::per_day()` 用的是同一个口径——
    /// 早期实现混用了 `length`，两者不一致时组数会算错。
    pub fn total_groups(&self) -> usize {
        let per_day = self.words_per_group();
        let length = self
            .boot
            .base
            .study_dict()
            .map(|dict| dict.effective_length())
            .unwrap_or(0);
        length.div_ceil(per_day).max(1)
    }

    /// 跳到指定组（1 起）重新开始本轮。
    pub fn jump_to_group(&mut self, group: usize) {
        let group = group.clamp(1, self.total_groups());
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let task = session.create_task_from_group(
            &mut self.boot.base,
            &self.boot.settings,
            &mut self.rng,
            group,
        );
        if task.is_empty() {
            self.toast(
                NoticeLevel::Warning,
                crate::domain::i18n::tr("no_words_to_study"),
            );
            return;
        }
        let mode = self.boot.settings.word_practice_mode;
        self.begin_session_with_task(task, mode);
        self.toast(NoticeLevel::Success, format!("已跳到第 {group} 组"));
    }

    /// 重学当前组：按组重建会话，词表回到组首。
    fn repeat_current_group(&mut self) {
        let group = self.current_group();
        self.jump_to_group(group);
    }

    /// 上一组 / 下一组。
    fn shift_group(&mut self, delta: i32) {
        let group = (self.current_group() as i32 + delta).clamp(1, self.total_groups() as i32);
        self.jump_to_group(group as usize);
    }

    /// 默写当前组：按组重建会话，但用默写模式。
    fn dictate_current_group(&mut self) {
        let group = self.current_group();
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let task = session.create_task_from_group(
            &mut self.boot.base,
            &self.boot.settings,
            &mut self.rng,
            group,
        );
        if task.is_empty() {
            self.toast(
                NoticeLevel::Warning,
                crate::domain::i18n::tr("no_words_to_study"),
            );
            return;
        }
        self.begin_session_with_task(task, WordPracticeMode::DictationOnly);
        self.toast(NoticeLevel::Success, format!("第 {group} 组进入默写"));
    }

    // ── 收藏到指定词典 ───────────────────────────────────────────────────

    /// 可收藏的目标词典（收藏 + 自建词典）。
    pub fn collectible_dicts(&self) -> Vec<(usize, String)> {
        self.boot
            .base
            .collectible_dict_indices()
            .into_iter()
            .filter_map(|index| {
                self.boot
                    .base
                    .word
                    .book_list
                    .get(index)
                    .map(|dict| (index, dict.name.clone()))
            })
            .collect()
    }

    fn open_collect_picker(&mut self) {
        let total = self.collectible_dicts().len();
        if total == 0 {
            self.toast(NoticeLevel::Warning, "没有可收藏的词典");
            return;
        }
        self.collect_picker = Some(CollectPickerState { cursor: 0 });
    }

    fn move_collect_cursor(&mut self, delta: i32) {
        let total = self.collectible_dicts().len() as i32;
        if total == 0 {
            return;
        }
        let Some(picker) = self.collect_picker.as_mut() else {
            return;
        };
        let next = (picker.cursor as i32 + delta).clamp(0, total - 1);
        picker.cursor = next as usize;
    }

    /// 把当前词收藏到选中的词典。
    fn select_collect_dict(&mut self) {
        let Some(picker) = self.collect_picker.take() else {
            return;
        };
        let Some((index, name)) = self.collectible_dicts().get(picker.cursor).cloned() else {
            return;
        };
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let word = session.current_word().word.to_lowercase();
        // 同一个按钮是开关：已经在目标词典里时这次是「取消收藏」，提示也要跟着变，
        // 否则取消收藏之后界面还说「已收藏到」。
        let was_there = self
            .boot
            .base
            .word
            .book_list
            .get(index)
            .map(|dict| {
                dict.words
                    .iter()
                    .any(|item| item.word.to_lowercase() == word)
            })
            .unwrap_or(false);
        session.toggle_collect_to(&mut self.boot.base, index);
        let message = if was_there {
            format!("已从「{name}」取消收藏")
        } else {
            format!("已收藏到「{name}」")
        };
        self.toast(
            if was_there {
                NoticeLevel::Info
            } else {
                NoticeLevel::Success
            },
            message,
        );
        self.schedule_practice_save();
    }

    // ── 单词测试 ─────────────────────────────────────────────────────────

    /// 开始单词测试：题面是一题 4 选 1。
    ///
    /// 对齐上游 `words-test/[id].vue`：「单词测试」用今日任务的复习词，
    /// 「随机单词测试」用整本词库打乱；题目的候选池始终是整本词库。
    pub fn start_word_test(&mut self, mode: WordPracticeMode) {
        let Some(dict) = self.boot.base.study_dict() else {
            return;
        };
        let pool = dict.words.clone();
        if pool.is_empty() {
            self.toast(NoticeLevel::Warning, "没有可测试的单词");
            return;
        }
        let mut words = match mode {
            WordPracticeMode::ReviewWordsTest => {
                // 用**今日任务**的复习词出题（对齐上游 `routeData.taskWords.review`）。
                // 早期实现从 `self.session` 取，而单词测试模式在任何会话创建
                // 之前就调用了它，`session` 必然是 `None`，于是永远退化成整本
                // 词库随机出题。
                let review = self
                    .today_task_words()
                    .map(|task| task.review)
                    .unwrap_or_default();
                if review.is_empty() {
                    let mut all = pool.clone();
                    shuffle(&mut self.rng, &mut all);
                    all
                } else {
                    review
                }
            }
            _ => {
                let mut all = pool.clone();
                shuffle(&mut self.rng, &mut all);
                all
            }
        };
        words.truncate(100);
        let question = words.first().and_then(|word| {
            crate::domain::question::build_question(word, &pool, &mut self.rng, 4)
        });
        self.word_test = Some(WordTestState {
            words,
            pool,
            index: 0,
            question,
            selected: None,
            correct: 0,
            wrong: 0,
        });
        // 单词测试有自己的计时起点，不复用上一轮练习的 `stat.spend`。
        self.word_test_spend = 0;
        self.last_timer_tick = timer::now_ms();
        self.set_screen(Screen::WordTest);
        self.summary = None;
        // 对齐上游 `words-test/[id].vue` 的 `init()`：开着「单词自动发音」
        // 时，进入测试就朗读当前题。
        self.word_test_speak();
    }

    /// 回答当前题。
    ///
    /// 答对 / 答错各响一声提示音（对齐上游 `words-test/[id].vue` 的
    /// `playCorrect()` / `playBeep()`），答错时把答案记进错词本。
    fn word_test_choose(&mut self, index: usize) {
        let (correct, answer) = {
            let Some(state) = self.word_test.as_mut() else {
                return;
            };
            if state.selected.is_some() {
                return;
            }
            let Some(question) = state.question.as_ref() else {
                return;
            };
            if index >= question.candidates.len() {
                return;
            }
            state.selected = Some(index);
            let correct = index == question.correct_index;
            if correct {
                state.correct += 1;
                (true, None)
            } else {
                state.wrong += 1;
                // 答错：把正确答案放进错词本
                (
                    false,
                    Some(question.candidates[question.correct_index].word.clone()),
                )
            }
        };
        if correct {
            crate::audio::play_correct(&self.boot.settings);
            return;
        }
        crate::audio::play_wrong(&self.boot.settings);
        if let Some(answer) = answer {
            if let Some(wrong) = self.boot.base.wrong_mut() {
                if !wrong
                    .words
                    .iter()
                    .any(|item| item.word.eq_ignore_ascii_case(&answer.word))
                {
                    wrong.words.push(answer);
                }
                wrong.length = wrong.words.len();
            }
            self.save_dict_now();
        }
    }

    /// 下一题；答完最后一题时给结算。
    fn word_test_next(&mut self) {
        let Some(state) = self.word_test.as_mut() else {
            return;
        };
        if state.selected.is_none() {
            return;
        }
        if state.index + 1 >= state.words.len() {
            self.finish_word_test();
            return;
        }
        state.index += 1;
        state.selected = None;
        let question = state.words.get(state.index).and_then(|word| {
            crate::domain::question::build_question(word, &state.pool, &mut self.rng, 4)
        });
        state.question = question;
        // 切题后朗读新题（对齐上游 `next()` 里的 `playCurrentWord(false)`）。
        self.word_test_speak();
    }

    /// 单词测试结算。
    fn finish_word_test(&mut self) {
        let Some(state) = self.word_test.take() else {
            return;
        };
        let total = state.correct + state.wrong;
        let accuracy = if total == 0 {
            100
        } else {
            ((state.correct as f64 / total as f64) * 100.0).round() as u32
        };
        // 单词测试有自己的用时统计，不复用上一轮练习残留的 `stat.spend`。
        let spend = self.word_test_spend;
        // 用时写进当前词典的 statistics——否则这一轮在统计页里完全看不见。
        // 与文章跟打同口径（见 `finish_article_practice`）。
        if spend > 0
            && let Some(dict) = self.boot.base.study_dict_mut()
        {
            let now = timer::now_ms();
            dict.statistics.push(Statistics {
                start_date: now,
                spend,
                total,
                new_words: 0,
                review: total,
                wrong: state.wrong,
                title: None,
                segments: None,
                session_role: Some("single".to_string()),
            });
            self.save_dict_now();
        }
        // 单词测试只复习既有词条、不推进词典进度，结算显示词典的真实进度。
        // 早期实现填「0 / 题目数 / 已完成」，界面上是「学习进度 0 / 12 已完成」
        // 加一根 0% 的进度条，和 docs/app.md 描述的口径也不符。
        let progress = self
            .boot
            .base
            .study_dict()
            .map(|dict| dict.progress())
            .unwrap_or_default();
        self.summary = Some(SummaryData {
            kind: SummaryKind::Word,
            spend_ms: spend,
            accuracy,
            new_words: 0,
            review: total,
            wrong: state.wrong,
            last_learn_index: progress.learned,
            length: progress.total,
            complete: progress.complete,
            wrong_top: Vec::new(),
            week_days: [None; 7],
            focus: SummaryButton::default(),
        });
        // 单词测试没有练习会话，结算后要回主页——停在 `Screen::Practice`
        // 会渲染成一个没有会话的空白页，且没有任何退路。
        self.set_screen(Screen::Home);
    }

    /// 退出单词测试，回主页。
    pub fn leave_word_test(&mut self) {
        self.word_test = None;
        self.word_test_spend = 0;
        self.set_screen(Screen::Home);
        self.refresh_stats();
        self.refresh_task_preview();
    }

    // ── 自定义练习流程 ─────────────────────────────────────────────────────

    /// 下一轮练习真正会跑的流程 id；`None` 表示当前模式下没有流程会执行。
    ///
    /// 这是流程页 `●` 的唯一事实来源：它和 `start_practice_with_mode` 取
    /// 配置走同一个 `active_flow`，所以「标了 `●` 的流程」与「下一轮实际
    /// 跑的流程」不可能分叉。两种情况下返回 `None`：
    ///
    /// - 练习模式是「自定义流程」但还没有启用的自建流程：此时开练会被直接
    ///   拒绝，界面也不该标一个根本启动不了的东西；
    /// - 练习模式是单词测试（4 选 1 答题）：`start_practice_with_mode` 直接
    ///   分流到 `start_word_test`，压根不加载流程。`get_flow_id_for_mode` 对
    ///   这两种模式兜底成 `system` 只是为了给会话层的 `&'static str` 收口，
    ///   不能据此认为下一轮会跑「学习」流程——那会在流程页造一个假的 `●`。
    pub fn effective_flow_id(&self) -> Option<String> {
        let mode = self.boot.settings.word_practice_mode;
        if crate::domain::constants::is_words_test_mode(mode) {
            return None;
        }
        if mode == WordPracticeMode::Custom && self.flow_store.active().is_none() {
            return None;
        }
        Some(self.active_flow(mode).id)
    }

    /// 流程条目数（与 `flow_entries().len()` 相同，但不构造条目）。
    ///
    /// 滚动偏移与越界判断只需要条数：每帧都重建 7 份内置流程配置（含
    /// nodes / steps 的 Vec 与 String）没有意义。
    pub fn flow_entry_count(&self) -> usize {
        crate::domain::flow::BUILTIN_FLOW_MODES.len() + self.flow_store.flows.len()
    }

    /// 流程列表：先列 7 个内置流程，再列自建流程。
    ///
    /// `active`（也就是列表里的 `●`）只表示「下一轮练习实际会跑的流程」，
    /// 因此与顶栏「模式」永远一致。自建流程被启用、但练习模式还没切到
    /// 「自定义流程」时，它只有 `enabled`（界面标「（已启用）」），不再
    /// 抢 `●`。早期把「已启用」和「将实际使用」混成一个 `active`：启用
    /// 自建流程后 `●` 立刻跳到自建行、页头「当前」跟着报自建流程名，而
    /// 下一轮实际跑的仍是当前模式的内置流程。
    pub fn flow_entries(&self) -> Vec<FlowEntry> {
        let effective = self.effective_flow_id();
        let mut entries: Vec<FlowEntry> = Vec::new();
        for flow_mode in crate::domain::flow::BUILTIN_FLOW_MODES {
            let config = crate::domain::flow::flow_for_mode(flow_mode);
            let active = effective.as_deref() == Some(config.id.as_str());
            entries.push(FlowEntry {
                id: config.id.clone(),
                name: crate::domain::constants::practice_mode_name(flow_mode).to_string(),
                config,
                custom: false,
                active,
                enabled: false,
            });
        }
        for (id, flow) in &self.flow_store.flows {
            // 正常存档里 `config.id` 与 `flows` 的 key 一致；手工改过的
            // flows.json 可能对不上，两个都认，避免出现「已启用却一行都没标」。
            let active = effective.as_deref() == Some(id.as_str())
                || effective.as_deref() == Some(flow.config.id.as_str());
            entries.push(FlowEntry {
                id: id.clone(),
                name: flow.name.clone(),
                config: flow.config.clone(),
                custom: true,
                active,
                enabled: self.flow_store.active_id == *id,
            });
        }
        entries
    }

    /// 打开流程页。
    pub fn open_flows(&mut self) {
        self.set_screen(Screen::Flows);
        self.flow_cursor = 0;
        self.flow_editing = false;
        self.flow_node_cursor = 0;
        self.flow_step_cursor = 0;
    }

    /// 移动流程列表的光标。
    fn move_flow_cursor(&mut self, delta: i32) {
        let total = self.flow_entries().len() as i32;
        if total == 0 {
            return;
        }
        let next = (self.flow_cursor as i32 + delta).clamp(0, total - 1);
        self.flow_cursor = next as usize;
    }

    /// 启用选中的流程。
    ///
    /// 内置流程就是它对应的练习模式：启用它必须把模式写回设置并落盘，
    /// 否则界面说「已切回内置流程」、实际练习仍按旧模式跑。
    fn activate_flow(&mut self) {
        // 编辑态下 `Enter` 是误按：`focus_action` 把它统一翻成 `ActivateFocus`，
        // 先于页面键位生效，而编辑键位里根本没有它。放过去就会静默换掉
        // 「启用中的流程」并写 `flows.json`，用户其实只是在改结构。
        if self.flow_editing {
            self.toast(NoticeLevel::Warning, "编辑中，按 Esc 退出编辑后再启用");
            return;
        }
        let Some(entry) = self.flow_entries().get(self.flow_cursor).cloned() else {
            return;
        };
        if entry.custom {
            self.flow_store.activate(&entry.id);
            self.save_flow_store();
            // 「启用」不等于「生效」：模式还是内置流程时下一轮不会按它编排，
            // 提示里必须说清楚，否则用户以为已经把练习切过去了。
            let message = format!("已启用「{}」{}", entry.name, self.flow_activation_suffix());
            self.toast(NoticeLevel::Success, message);
            return;
        }
        // 切回内置流程 = 清掉自建流程的启用位，并把该流程对应的模式写回设置。
        self.flow_store.activate("");
        self.save_flow_store();
        self.boot.settings.word_practice_mode = entry.config.mode;
        self.save_settings_now();
        self.refresh_task_preview();
        self.toast(
            NoticeLevel::Success,
            format!("已启用内置流程「{}」", entry.name),
        );
    }

    /// 自建流程启用后是否立刻生效——不生效时补一句怎么切过去。
    ///
    /// 只有练习模式是「自定义流程」时 `active_flow` 才会取已启用的自建流程；
    /// 其余模式下一轮仍跑内置流程，所以提示不能只说「已启用」。
    fn flow_activation_suffix(&self) -> &'static str {
        if self.boot.settings.word_practice_mode == WordPracticeMode::Custom {
            ""
        } else {
            "；练习模式切到「自定义流程」后生效"
        }
    }

    /// 以选中的流程为模板新建一份自建副本。
    fn duplicate_flow(&mut self) {
        let Some(entry) = self.flow_entries().get(self.flow_cursor).cloned() else {
            return;
        };
        let id = self.flow_store.unique_custom_id();
        let now = timer::now_ms();
        let mut config = entry.config.clone();
        config.id = id.clone();
        config.mode = crate::domain::types::WordPracticeMode::Custom;
        let name = format!("{} 副本", entry.name);
        self.flow_store.upsert(
            &id,
            crate::domain::flow::store::StoredFlow {
                name: name.clone(),
                config,
                created_at: now,
                updated_at: now,
            },
        );
        self.flow_store.activate(&id);
        self.save_flow_store();
        self.flow_cursor = self.flow_entries().len().saturating_sub(1);
        self.toast(
            NoticeLevel::Success,
            format!("已新建并启用「{name}」{}", self.flow_activation_suffix()),
        );
    }

    /// 删除选中的自建流程。
    fn delete_flow(&mut self) {
        let Some(entry) = self.flow_entries().get(self.flow_cursor).cloned() else {
            return;
        };
        if !entry.custom {
            self.toast(NoticeLevel::Warning, "内置流程不能删除");
            return;
        }
        self.flow_store.remove(&entry.id);
        self.save_flow_store();
        self.flow_cursor = self.flow_cursor.saturating_sub(1);
        self.toast(NoticeLevel::Success, "已删除流程");
    }

    /// 进入 / 退出结构编辑。
    fn toggle_flow_edit(&mut self) {
        let Some(entry) = self.flow_entries().get(self.flow_cursor).cloned() else {
            return;
        };
        if !entry.custom {
            self.toast(NoticeLevel::Warning, "内置流程不能编辑，请先新建副本");
            return;
        }
        self.flow_editing = !self.flow_editing;
        self.flow_node_cursor = 0;
        self.flow_step_cursor = 0;
    }

    /// 编辑模式下移动光标。
    fn move_flow_edit_cursor(&mut self, delta: i32) {
        if !self.flow_editing {
            self.move_flow_cursor(delta);
            return;
        }
        let Some(entry) = self.flow_entries().get(self.flow_cursor).cloned() else {
            return;
        };
        let node_count = entry.config.nodes.len() as i32;
        if node_count == 0 {
            return;
        }
        let node = (self.flow_node_cursor as i32 + delta).clamp(0, node_count - 1) as usize;
        self.flow_node_cursor = node;
        let step_count = entry.config.nodes[node].steps.len() as i32;
        self.flow_step_cursor = self.flow_step_cursor.min(step_count.max(1) as usize - 1);
    }

    /// 编辑模式下移动「当前节点里的步骤光标」。
    ///
    /// 节点光标走 ↑/↓（`move_flow_edit_cursor`），步骤光标走 `h` / `l`：
    /// 没有它，`d` / `s` / `g` 永远作用在 0 号或刚新增的那一步上。
    fn move_flow_step_cursor(&mut self, delta: i32) {
        if !self.flow_editing {
            return;
        }
        let Some(entry) = self.flow_entries().get(self.flow_cursor).cloned() else {
            return;
        };
        let node = self
            .flow_node_cursor
            .min(entry.config.nodes.len().saturating_sub(1));
        let Some(node) = entry.config.nodes.get(node) else {
            return;
        };
        if node.steps.is_empty() {
            return;
        }
        let last = node.steps.len() as i32 - 1;
        self.flow_step_cursor = (self.flow_step_cursor as i32 + delta).clamp(0, last) as usize;
    }

    /// 编辑模式下切换节点。
    fn flow_next_node(&mut self) {
        let Some(entry) = self.flow_entries().get(self.flow_cursor).cloned() else {
            return;
        };
        if entry.config.nodes.is_empty() {
            return;
        }
        self.flow_node_cursor = (self.flow_node_cursor + 1) % entry.config.nodes.len();
        self.flow_step_cursor = 0;
    }

    /// 编辑模式下追加一个步骤。
    fn flow_add_step(&mut self) {
        let Some(entry) = self.flow_entries().get(self.flow_cursor).cloned() else {
            return;
        };
        if !entry.custom {
            return;
        }
        let node = self
            .flow_node_cursor
            .min(entry.config.nodes.len().saturating_sub(1));
        let Some(flow) = self.flow_store.flows.get_mut(&entry.id) else {
            return;
        };
        let Some(node) = flow.config.nodes.get_mut(node) else {
            return;
        };
        // 在当前步骤之后插入，模板按 跟写 → 拼写 → 自测 → 听写 → 默写 循环
        let template = node
            .steps
            .get(self.flow_step_cursor)
            .map(|step| step.template_id)
            .unwrap_or(PracticeStepTemplateId::FollowWrite);
        let next = match template {
            PracticeStepTemplateId::FollowWrite => PracticeStepTemplateId::Spell,
            PracticeStepTemplateId::Spell => PracticeStepTemplateId::Identify,
            PracticeStepTemplateId::Identify => PracticeStepTemplateId::Listen,
            PracticeStepTemplateId::Listen => PracticeStepTemplateId::Dictation,
            PracticeStepTemplateId::Dictation => PracticeStepTemplateId::FollowWrite,
        };
        let step = crate::domain::flow::PracticeFlowStep {
            template_id: next,
            word_advance: crate::domain::flow::WordAdvance::Increment,
            on_end: Vec::new(),
            shuffle_on_enter: false,
        };
        let index = (self.flow_step_cursor + 1).min(node.steps.len());
        node.steps.insert(index, step);
        self.flow_step_cursor = index;
        self.touch_flow(&entry.id);
    }

    /// 编辑模式下删除当前步骤。
    fn flow_remove_step(&mut self) {
        let Some(entry) = self.flow_entries().get(self.flow_cursor).cloned() else {
            return;
        };
        if !entry.custom {
            return;
        }
        let node = self
            .flow_node_cursor
            .min(entry.config.nodes.len().saturating_sub(1));
        let Some(flow) = self.flow_store.flows.get_mut(&entry.id) else {
            return;
        };
        let Some(node) = flow.config.nodes.get_mut(node) else {
            return;
        };
        if node.steps.len() <= 1 {
            self.toast(NoticeLevel::Warning, "每个节点至少保留一个步骤");
            return;
        }
        if self.flow_step_cursor < node.steps.len() {
            node.steps.remove(self.flow_step_cursor);
        }
        self.flow_step_cursor = self.flow_step_cursor.saturating_sub(1);
        self.touch_flow(&entry.id);
    }

    /// 编辑模式下切换当前步骤的「进入时乱序」。
    fn flow_toggle_shuffle(&mut self) {
        let Some(entry) = self.flow_entries().get(self.flow_cursor).cloned() else {
            return;
        };
        if !entry.custom {
            return;
        }
        let node = self
            .flow_node_cursor
            .min(entry.config.nodes.len().saturating_sub(1));
        let Some(flow) = self.flow_store.flows.get_mut(&entry.id) else {
            return;
        };
        let Some(node) = flow.config.nodes.get_mut(node) else {
            return;
        };
        if let Some(step) = node.steps.get_mut(self.flow_step_cursor) {
            step.shuffle_on_enter = !step.shuffle_on_enter;
        }
        self.touch_flow(&entry.id);
    }

    /// 编辑模式下切换当前步骤是否「组内巩固」。
    fn flow_toggle_word_loop(&mut self) {
        let Some(entry) = self.flow_entries().get(self.flow_cursor).cloned() else {
            return;
        };
        if !entry.custom {
            return;
        }
        let node = self
            .flow_node_cursor
            .min(entry.config.nodes.len().saturating_sub(1));
        let Some(flow) = self.flow_store.flows.get_mut(&entry.id) else {
            return;
        };
        let Some(node) = flow.config.nodes.get_mut(node) else {
            return;
        };
        if let Some(step) = node.steps.get_mut(self.flow_step_cursor) {
            step.word_advance = match &step.word_advance {
                crate::domain::flow::WordAdvance::WordLoop { .. } => {
                    crate::domain::flow::WordAdvance::Increment
                }
                _ => crate::domain::flow::WordAdvance::WordLoop {
                    group_size: crate::domain::constants::GROUP_SIZE,
                    sub_steps: vec![PracticeStepTemplateId::Spell.into()],
                },
            };
        }
        self.touch_flow(&entry.id);
    }

    /// 标记流程已修改并落盘。
    fn touch_flow(&mut self, id: &str) {
        let now = timer::now_ms();
        if let Some(flow) = self.flow_store.flows.get_mut(id) {
            flow.updated_at = now;
        }
        self.save_flow_store();
    }

    /// 写回流程存档。
    fn save_flow_store(&mut self) {
        // 启动时读不出来的 flows.json 本次运行只读：写回会用内存里的空集合
        // 覆盖原档，把用户的流程全删掉。
        if self.skip_unreadable_save(UnreadableSave::Flows) {
            return;
        }
        if let Err(err) = self.store.save_flows(&self.flow_store) {
            self.toast(NoticeLevel::Error, format!("保存流程失败: {err}"));
        }
    }

    // ── 文章背诵 ─────────────────────────────────────────────────────────

    /// 打开文章书本列表。
    ///
    /// 这是进入文章页的**唯一**入口：主页按 `a`、侧栏 / 顶栏点「文章」、
    /// 数字键 `2` 都走它。文章资源是懒加载的——不在这儿把书本与文章载入，
    /// 右边的文章列表就是空的（早期只有 `a` 那条路径会载入，其余入口
    /// 进去是个空页）。
    pub fn open_articles(&mut self) {
        // 先切页再载入：读取失败时也留在文章页并提示，而不是把用户
        // 留在原地、让人以为点击没生效。
        self.set_screen(Screen::Articles);
        self.article_book_cursor = 0;
        self.article_cursor = 0;
        // 进页先在左栏（书本列表）：和主页一样，← 进导航、→ 回内容；
        // 这里左栏是书本、右栏是文章。
        self.article_pane_left = true;
        self.article_books.clear();
        self.article_list.clear();
        // 列表上的「上次第 N 句」标记来自磁盘上的断点缓存，每次进页都刷新。
        self.refresh_article_resume();
        let Some(paths) = self.paths.clone() else {
            return;
        };
        match crate::domain::article::load_books(&paths) {
            Ok(books) => {
                self.article_books = books;
                // 立刻载入第一本书的文章——早期实现只在移动书本光标时才载入，
                // 第一次进文章页右边是空的，看不到任何文章。
                self.load_selected_book();
            }
            Err(err) => {
                self.toast(NoticeLevel::Error, format!("读取文章目录失败: {err}"));
            }
        }
    }

    /// 移动书本列表的光标。
    ///
    /// 滚轮 / 点击落在书本栏时，当前栏（高亮）跟着切到左栏，之后的 ↑/↓ 也
    /// 继续换书。只有**真的换了书**才重置文章光标并重读文章文件：光标已经在
    /// 边界上（只有一本书，或滚轮停在最后一本书）时不该把用户挑好的文章光标
    /// 打回第一篇，也不必每格滚轮都读一遍文件。
    fn move_article_book(&mut self, delta: i32) {
        let total = self.article_books.len() as i32;
        if total == 0 {
            return;
        }
        self.article_pane_left = true;
        let next = (self.article_book_cursor as i32 + delta).clamp(0, total - 1) as usize;
        if next == self.article_book_cursor {
            return;
        }
        self.article_book_cursor = next;
        self.article_cursor = 0;
        self.load_selected_book();
    }

    /// 移动文章列表的光标。
    ///
    /// 与 `move_article_book` 对称：落在文章栏的滚轮 / 点击把当前栏切到右栏，
    /// 只移动文章光标，书本与已载入的文章列表原样保留。
    fn move_article(&mut self, delta: i32) {
        let total = self.article_list.len() as i32;
        if total == 0 {
            return;
        }
        self.article_pane_left = false;
        let next = (self.article_cursor as i32 + delta).clamp(0, total - 1);
        self.article_cursor = next as usize;
    }

    /// 选中一篇文章开始练习。
    fn select_article(&mut self) {
        let index = self.article_cursor;
        self.start_article_practice(index);
    }

    /// 加载选中书本里的文章。
    fn load_selected_book(&mut self) {
        let Some(paths) = self.paths.clone() else {
            return;
        };
        let Some(book) = self.article_books.get(self.article_book_cursor).cloned() else {
            self.article_list.clear();
            return;
        };
        match crate::domain::article::load_articles(&paths, &book) {
            Ok(articles) => self.article_list = articles,
            Err(err) => {
                self.article_list.clear();
                self.toast(NoticeLevel::Error, format!("读取文章失败: {err}"));
            }
        }
    }

    /// 开始一篇文章的跟打练习。
    pub fn start_article_practice(&mut self, index: usize) {
        let Some(article) = self.article_list.get(index).cloned() else {
            return;
        };
        let mut sentences: Vec<crate::domain::article::Sentence> = Vec::new();
        let mut section_starts: Vec<usize> = Vec::new();
        for section in &article.sections {
            if section.is_empty() {
                continue;
            }
            section_starts.push(sentences.len());
            sentences.extend(section.iter().cloned());
        }
        if sentences.is_empty() {
            self.toast(NoticeLevel::Warning, "这篇文章没有可练习的句子");
            return;
        }
        // 跟打内容是字母、数字与词间空格：整篇都是标点 / 空白时没有可打的内容。
        if sentences
            .iter()
            .all(|sentence| sentence.typing_target().is_empty())
        {
            self.toast(
                NoticeLevel::Warning,
                "这篇文章没有可跟打的内容（只有标点或空白）",
            );
            return;
        }
        // 缓存命中同一篇文章时从断点句子续打；其余文章从头开始。
        // 缓存里的文章 id 与当前书目对不上（换了书、资源更新）时干脆不用，
        // 避免把旧进度硬套到另一篇文章上。
        let resume = self
            .article_resume
            .as_ref()
            .filter(|cache| cache.article_id == article.id)
            .cloned();
        let total = sentences.len();
        let mut start_index = resume
            .as_ref()
            .map(|cache| cache.sentence_index.min(total - 1))
            .unwrap_or(0);
        let mut finished = resume
            .as_ref()
            .map(|cache| cache.finished.min(total))
            .unwrap_or(0);
        let wrong_sentences = resume
            .as_ref()
            .map(|cache| cache.wrong_sentences.min(finished))
            .unwrap_or(0);
        let spend = resume.as_ref().map(|cache| cache.spend).unwrap_or(0);
        let resumed = resume.is_some();
        // 落点句子可能没有跟打内容（旧缓存 / 纯标点句）：向后跳到最近的
        // 一句有内容的位置，跳过的句子按已完成计。
        while start_index < total && sentences[start_index].typing_target().is_empty() {
            start_index += 1;
            finished += 1;
        }
        if start_index >= total {
            // 极端情况：断点落在篇尾的纯标点句之后，回退到最后一个有内容的句子。
            start_index = (0..total)
                .rev()
                .find(|position| !sentences[*position].typing_target().is_empty())
                .unwrap_or(0);
        }
        self.article_practice = Some(ArticlePracticeState {
            article_id: article.id,
            title: article.title.clone(),
            sentences,
            section_starts,
            index: start_index,
            typing: Default::default(),
            finished,
            wrong_sentences,
            spend,
            // 两个开关都跟练习页保持一致：译文默认开、计时默认走。
            // 它们只影响本次跟打的显示与计时，不写进断点缓存。
            show_translate: true,
            paused: false,
        });
        self.set_screen(Screen::ArticlePractice);
        self.stat = PracticeState::default();
        self.last_timer_tick = timer::now_ms();
        if resumed {
            self.toast(NoticeLevel::Info, "已继续上次文章跟打");
        }
        self.speak_current_sentence();
    }

    /// 把当前文章跟打进度写进断点缓存。
    ///
    /// 跟单词练习一样是「防抖 + 定期」：每完成一句立刻排一次延迟保存，
    /// 另有 30 秒整点兜底，避免用户直接杀进程时丢掉最后几句。
    pub fn save_article_practice_now(&mut self) {
        if self.skip_unreadable_save(UnreadableSave::ArticlePractice) {
            self.pending_article_save = None;
            return;
        }
        let Some(practice) = self.article_practice.as_ref() else {
            let _ = self.store.remove_practice_article();
            self.pending_article_save = None;
            self.article_resume = None;
            return;
        };
        let cache = crate::domain::article::ArticleCache {
            article_id: practice.article_id,
            sentence_index: practice.index,
            finished: practice.finished,
            wrong_sentences: practice.wrong_sentences,
            total: practice.sentences.len(),
            spend: practice.spend,
        };
        let envelope = crate::domain::article::ArticleCacheEnvelope {
            practice_data: cache,
            stat_store_data: None,
        };
        if let Err(err) = self.store.save_practice_article(Some(&envelope)) {
            self.toast(NoticeLevel::Error, format!("保存文章练习进度失败: {err}"));
        }
        self.pending_article_save = None;
    }

    /// 排一次延迟保存（防抖）。
    fn schedule_article_save(&mut self) {
        self.pending_article_save = Some(timer::now_ms() + 500);
    }

    /// 读取文章断点缓存到 `article_resume`（只读，不切换页面）。
    ///
    /// 启动时调一次，用于提示损坏/版本不支持的缓存；进入文章页时再调一次，
    /// 保证列表上的「上次第 N 句」标记与磁盘一致。缓存里的文章 id 在当前
    /// 书目里找不到时只影响「能否续打」，标记自然也不会出现——不硬套。
    fn refresh_article_resume(&mut self) {
        let loaded = self.store.load_practice_article();
        if let LoadStatus::Unreadable(reason) = &loaded.status {
            // 读不出来的缓存只提示一次；本次运行内对这份文件只读。
            if self.article_unreadable.is_none() {
                self.article_unreadable = Some(reason.clone());
                if let Some(notice) = loaded.cache_notice() {
                    self.toast(NoticeLevel::Warning, notice);
                }
            }
        } else if let Some(notice) = loaded.cache_notice() {
            self.toast(NoticeLevel::Warning, notice);
        }
        self.article_resume = loaded
            .value
            .map(|envelope| envelope.practice_data)
            .filter(|cache| cache.article_id > 0 && cache.total > 0);
    }

    /// 朗读当前句子。
    fn speak_current_sentence(&mut self) {
        let Some(practice) = self.article_practice.as_ref() else {
            return;
        };
        let Some(sentence) = practice.sentences.get(practice.index) else {
            return;
        };
        let text = sentence.text.trim().to_string();
        if text.is_empty() {
            return;
        }
        crate::audio::speak_sentence(&self.boot.settings, &text);
    }

    /// 处理文章跟打的一个按键。
    ///
    /// 跟打内容是字母、数字与词间空格；标点、符号按下后直接忽略（不计错
    /// 也不前进）。词间空格可以省略：不打空格直接按下一个单词的字母时按
    /// 「空格已正确输入」处理，只有字母 / 数字打错才计错。打错的字符同样
    /// 会记录并前移，错误标记留在它真正发生的位置上，而不是钉在进度最前面。
    fn article_typing_key(&mut self, key: ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let ignore_case = self.boot.settings.ignore_case;
        let Some(practice) = self.article_practice.as_mut() else {
            return;
        };
        let Some(sentence) = practice.sentences.get(practice.index) else {
            return;
        };
        let target = sentence.typing_target();
        if target.is_empty() {
            return;
        }
        match key.code {
            KeyCode::Char(character)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                practice.typing.input(&target, character, ignore_case);
            }
            KeyCode::Backspace => practice.typing.backspace(),
            _ => {}
        }
        // 整句输完 → 下一句（打错的字符不影响推进，本句会记一次错误）
        if practice.typing.is_done(target.len()) {
            self.finish_article_sentence();
        }
    }

    /// 完成一句，进入下一句。
    fn finish_article_sentence(&mut self) {
        let Some(practice) = self.article_practice.as_mut() else {
            return;
        };
        if practice.typing.wrong {
            practice.wrong_sentences += 1;
        }
        practice.finished += 1;
        practice.index += 1;
        practice.typing.reset();
        // 纯标点 / 空白的句子没有跟打内容，直接跳过；
        // 如果跳过后已经到篇尾，这里会直接结算。
        self.advance_over_empty_article_sentences();
        if self.article_practice.is_some() {
            // 每完成一句就排一次保存——跟打随时可能被中断，句级粒度才不会
            // 丢掉已完成的部分。
            self.schedule_article_save();
            self.speak_current_sentence();
        }
    }

    /// 跳过没有跟打内容的句子（纯标点 / 空白），把它们记成已完成。
    ///
    /// 跟打目标只含字母、数字与词间空格，所以这类句子永远不可能被「打」到；
    /// 不跳过的话光标会停在它上面、每次按键都被忽略。全部句子都跳过时直接
    /// 结算。
    fn advance_over_empty_article_sentences(&mut self) {
        let Some(practice) = self.article_practice.as_mut() else {
            return;
        };
        while practice.index < practice.sentences.len()
            && practice.sentences[practice.index]
                .typing_target()
                .is_empty()
        {
            practice.finished += 1;
            practice.index += 1;
            practice.typing.reset();
        }
        if practice.index >= practice.sentences.len() {
            self.finish_article_practice();
        }
    }

    /// 文章练习结束，写统计并给结算。
    ///
    /// 文章跟打没有单词练习会话，不能套用会话结算那套「新词 / 复习 /
    /// 词典学习进度」。结算按文章口径给：完成句数、错句数与文章标题；
    /// 「本周记录」必须在上面把统计写进词典之后取，否则今天的打卡点
    /// 永远是空的（早期实现直接填 `[None; 7]`）。
    fn finish_article_practice(&mut self) {
        let Some(practice) = self.article_practice.take() else {
            return;
        };
        let length = practice.sentences.len();
        let done = practice.finished.min(length);
        let wrong = practice.wrong_sentences.min(done);
        let accuracy = if done == 0 {
            100
        } else {
            (((done - wrong) as f64 / done as f64) * 100.0).round() as u32
        };
        // 文章练习的统计写进当前词典的 statistics（带文章标题）
        if let Some(dict) = self.boot.base.study_dict_mut() {
            let now = timer::now_ms();
            let stat = Statistics {
                start_date: now,
                spend: practice.spend,
                total: done,
                new_words: 0,
                review: done,
                wrong,
                title: Some(practice.title.clone()),
                segments: None,
                session_role: Some("single".to_string()),
            };
            dict.statistics.push(stat);
        }
        self.save_dict_now();
        // 本周记录：只算当前词典，且要在上面的统计落盘之后取。
        let week_days = self
            .boot
            .base
            .study_dict()
            .map(|dict| crate::ui::insights::week_days_for_dict(dict, crate::ui::insights::today()))
            .unwrap_or([None; 7]);
        self.summary = Some(SummaryData {
            kind: SummaryKind::Article {
                article_id: practice.article_id,
                title: practice.title.clone(),
            },
            spend_ms: practice.spend,
            accuracy,
            new_words: 0,
            review: 0,
            wrong,
            last_learn_index: done,
            length,
            complete: done >= length,
            wrong_top: Vec::new(),
            week_days,
            focus: SummaryButton::default(),
        });
        // 文章跟打没有单词练习会话，结算后要回主页——停在 `Screen::Practice`
        // 会渲染成一个没有会话的空白页，且没有任何退路。
        self.set_screen(Screen::Home);
        // 整篇练完了，断点缓存没有意义——删掉，否则下次进文章页会「恢复」
        // 一篇已经练完的文章。读不出来的缓存不能删（内容只是本次读不到）。
        if !self.skip_unreadable_save(UnreadableSave::ArticlePractice) {
            let _ = self.store.remove_practice_article();
        }
        self.pending_article_save = None;
        self.article_resume = None;
    }

    // ── 词条管理 ─────────────────────────────────────────────────────────

    /// 打开词库页当前选中条目的词条管理页。
    ///
    /// 内置词典（收藏 / 错词 / 已掌握）的词条就在存档里，不经过 Catalog：
    /// 直接把 `studyIndex` 指向它即可，随后的读取 / 修改都落在 `dict.json`。
    /// 资源词库仍走 `select_dict`（按 id 从词条文件重新加载词表）。
    fn open_selected_words(&mut self) {
        let Some(entry) = self.dict_entry_at(self.dict_cursor) else {
            return;
        };
        let previous = self.boot.base.study_dict_index();
        if let Err(err) = self.switch_study_dict(DictSelection::Interactive(&entry.id)) {
            self.toast(NoticeLevel::Error, format!("打开词库失败: {err}"));
            return;
        }
        // 资源词库每次都按 id 从词条文件重新读词表，id 不变也换了一份。
        let replaced =
            entry.kind == DictEntryKind::Resource || previous != self.boot.base.study_dict_index();
        // 换了词表就复位排序方式（理由见 `App::reset_words_sort`）。
        if replaced {
            self.reset_words_sort();
        }
        // 换词典不一定换 id（同一个 id 从词条文件重新装载），缓存要跟着失效。
        self.touch_words();
        self.open_words();
    }

    /// 打开词条管理页。
    pub fn open_words(&mut self) {
        if self.boot.base.study_dict().is_none() {
            self.toast(NoticeLevel::Warning, "没有可管理的词库");
            return;
        }
        self.set_screen(Screen::Words);
        self.words_cursor = 0;
        self.words_filter.clear();
        self.words_search_focus = false;
        self.words_marked.clear();
        self.touch_words();
    }

    /// 当前词典里符合搜索词的词条下标。
    ///
    /// 一帧里会被渲染（页头 / 列表 / 布局）、焦点高亮与底栏提示各问一次，
    /// 结果按 [`WordsFilterCache`] 的键缓存：键不变就复用，一帧最多算一次。
    /// 返回 `Rc<[usize]>` 而不是 `Vec`——调用方只是读，复制一份下标表等于
    /// 把「每帧 6 次全量扫描」换成「每帧 6 次全量复制」。
    pub fn filtered_word_indices(&self) -> Rc<[usize]> {
        let dict = self.boot.base.study_dict();
        let dict_id = dict.map(|dict| dict.id.as_str());
        let words = dict.map_or(&[][..], |dict| dict.words.as_slice());
        if self.words_cache.borrow().is_valid(
            dict_id,
            words.len(),
            &self.words_filter,
            self.words_rev,
        ) {
            return self.words_cache.borrow().indices();
        }
        let indices = crate::domain::wordbook::filter_words(words, &self.words_filter);
        self.words_cache.borrow_mut().store(
            dict_id,
            words.len(),
            &self.words_filter,
            self.words_rev,
            indices,
        );
        self.words_cache.borrow().indices()
    }

    /// 词条页过滤结果被真正重算的次数（回归测试用：一帧最多一次）。
    ///
    /// 只给 `tests/words_filter_cache.rs` 数调用次数用，不是给业务调用的接口。
    #[doc(hidden)]
    pub fn words_filter_computations(&self) -> u64 {
        self.words_cache.borrow().computations()
    }

    /// 当前词典的词表被整份换掉（从词条文件重新载入 / 切到另一本词典）时，
    /// 排序方式回到「原序」。
    ///
    /// 排序只是本次运行里的视图顺序，页头会显示它（`SortOrder::label`）。换了
    /// 词表之后实际顺序已经不是排过的那个，标签必须跟着复位，否则页头在说谎：
    /// 排序不落盘（见 `cycle_words_sort`），切走再切回拿到的是词条文件里的顺序。
    fn reset_words_sort(&mut self) {
        self.words_sort = crate::domain::wordbook::SortOrder::Normal;
    }

    /// 词表变了：让过滤缓存失效。
    ///
    /// 凡是改写当前词典 `words`（内容 / 顺序 / 词数）的路径都必须调用它，
    /// 否则词条页会停在旧的过滤结果上。搜索词与切词典由缓存键自己兜底，
    /// 这里管的是「键看不出来」的那一半。
    fn touch_words(&mut self) {
        self.words_rev = self.words_rev.wrapping_add(1);
    }

    /// 当前词典是不是系统词典（收藏 / 错词 / 已掌握，词条存在存档里）。
    pub fn words_is_system(&self) -> bool {
        self.boot
            .base
            .study_dict()
            .map(|dict| dict.system)
            .unwrap_or(false)
    }

    /// 保存词表：系统词典存在存档里，其余词典写回词条文件。
    ///
    /// 词条文件写入**数据目录**（而不是资源目录里的内置词库），并用
    /// 「临时文件 + fsync + rename」的原子写——资源目录里的内置词库随发布包
    /// 分发，一旦被改写就再也恢复不了。
    fn persist_words(&mut self) {
        // 排序 / 改词条 / 删词条都从这里落盘，词表已经变过了。
        self.touch_words();
        if self.words_is_system() {
            self.save_dict_now();
            return;
        }
        let Some(dict) = self.boot.base.study_dict() else {
            return;
        };
        let Some(resource) = self.boot.catalog.find(&dict.id).cloned() else {
            self.toast(NoticeLevel::Warning, "找不到词库文件，改动没有保存");
            return;
        };
        let Some(path) = self.boot.catalog.dict_write_file(&resource) else {
            // 目录项的 url / language 被手改成了越界路径；`Catalog::load`
            // 已经丢掉这类条目，这里是「调用方自己构造了资源对象」的兜底。
            self.toast(NoticeLevel::Warning, "词库目录项的路径不安全，改动没有保存");
            return;
        };
        let word_count = dict.words.len();
        let text = match serde_json::to_string_pretty(&dict.words) {
            Ok(text) => text,
            Err(err) => {
                self.toast(NoticeLevel::Error, format!("保存词条失败: {err}"));
                return;
            }
        };
        if let Some(parent) = path.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            self.toast(
                NoticeLevel::Error,
                format!("创建目录 {} 失败: {err}", parent.display()),
            );
            return;
        }
        if let Err(err) = crate::store::write_atomic(&path, &text) {
            self.toast(
                NoticeLevel::Error,
                format!("写入 {} 失败: {err}", path.display()),
            );
            return;
        }
        // 词数有两个落地位置：词条文件本身，以及用户词库目录里的登记
        // 条目（`list/word.json` 的 `length`）。只写词条文件会让登记值
        // 停在旧词数——推荐列表、`tw doctor` 在词库还没被打开过时读的
        // 就是它。内置词库的资源文件只读、用户目录里也没有条目，这里
        // 自然跳过，界面上由「词条优先」的口径兜底。
        if let Err(err) = self
            .boot
            .catalog
            .sync_user_catalog_length(&resource.id_string(), word_count)
        {
            self.toast(NoticeLevel::Warning, format!("词库目录词数未更新: {err}"));
        }
        // 存档里的 `length` 与笔记也一起落盘：重启后当前词典还没加载
        // 词表时，界面读的就是这两个值。
        self.save_dict_now();
        self.toast(NoticeLevel::Success, "词条已保存");
    }

    /// 移动词条列表的光标。
    fn move_words_cursor(&mut self, delta: i32) {
        let total = self.filtered_word_indices().len() as i32;
        if total == 0 {
            self.words_cursor = 0;
            return;
        }
        let next = (self.words_cursor as i32 + delta).clamp(0, total - 1);
        self.words_cursor = next as usize;
    }

    /// 在搜索框里追加字符。
    fn words_search_push(&mut self, character: char) {
        if !self.words_search_focus {
            return;
        }
        self.words_filter.push(character);
        self.words_cursor = 0;
    }

    /// 删除搜索框的最后一个字符。
    fn words_search_backspace(&mut self) {
        if !self.words_search_focus {
            return;
        }
        self.words_filter.pop();
        self.words_cursor = 0;
    }

    /// 切换词条排序方式。
    ///
    /// 排序是**视图操作**，只改本次运行里的词条顺序，不写盘：
    ///
    /// - `words_sort` 本来就不是存档字段（重启恒为「原序」），早先把顺序写进
    ///   词条文件，重启后页头说「原序」、实际却是字母序，两边本来就不一致；
    /// - 早先每按一次 `o` 都要 `to_string_pretty` 整本词库 + 原子写 + 再存一次
    ///   `dict.json`：2607 词实测 51 ms、2 万词 126 ms 的界面冻结，还没算 fsync
    ///   与磁盘时间（同步盘 / 机械盘更久）。
    ///
    /// 词条**内容**的改动（编辑 / 删除 / 批量标记）仍然照旧落盘；那时写进文件的
    /// 是当时的顺序，所以「排序后再改一个词条」会把顺序一起带下去，这是词条文件
    /// 的固有形状，不是这里引入的。
    fn cycle_words_sort(&mut self) {
        self.words_sort = self.words_sort.next();
        let order = self.words_sort;
        let Some(dict) = self.boot.base.study_dict_mut() else {
            return;
        };
        // 排序前记住勾选的是哪些词，排序后按词重新定位下标。
        let marked_words: Vec<String> = self
            .words_marked
            .iter()
            .filter_map(|index| dict.words.get(*index).map(|word| word.word.clone()))
            .collect();
        let mut words = std::mem::take(&mut dict.words);
        crate::domain::wordbook::sort_words(&mut words, order, &mut self.rng);
        if let Some(dict) = self.boot.base.study_dict_mut() {
            dict.words = words;
        }
        self.words_marked = marked_words
            .iter()
            .filter_map(|word| {
                self.boot
                    .base
                    .study_dict()
                    .and_then(|dict| dict.words.iter().position(|item| &item.word == word))
            })
            .collect();
        // 顺序变了：过滤缓存靠词表版本号失效（`persist_words` 里的那次推进
        // 随「不落盘」一起去掉了，这里必须自己推进）。
        self.touch_words();
        self.toast(NoticeLevel::Success, format!("排序：{}", order.label()));
    }

    /// 切换搜索框的焦点。
    fn toggle_words_search(&mut self) {
        self.words_search_focus = !self.words_search_focus;
        if self.words_search_focus {
            self.words_filter.clear();
        }
        self.words_cursor = 0;
    }

    /// 勾选 / 取消勾选词条。
    ///
    /// `index` 是**要操作的词条下标**（过滤后的原始下标）。鼠标点击
    /// 传的是被点的那一行，空格键传的是光标所在行。
    pub fn words_toggle_mark(&mut self, index: usize) {
        match self.words_marked.iter().position(|item| *item == index) {
            Some(position) => {
                self.words_marked.remove(position);
            }
            None => self.words_marked.push(index),
        }
    }

    /// 词条页光标所指词条的原始下标（过滤后的行号 → 词典里的下标）。
    fn words_cursor_index(&self) -> Option<usize> {
        self.filtered_word_indices().get(self.words_cursor).copied()
    }

    /// 编辑当前词条。
    fn edit_current_word(&mut self) {
        let Some(index) = self.words_cursor_index() else {
            return;
        };
        self.open_word_edit(Some(index));
    }

    /// 切换词条编辑弹层的字段。
    fn move_word_edit_field(&mut self, delta: i32) {
        let Some(edit) = self.word_edit.as_mut() else {
            return;
        };
        let total = WordEditState::FIELDS as i32;
        edit.field = ((edit.field as i32 + delta).rem_euclid(total)) as usize;
    }

    /// 在词条编辑弹层里追加字符。
    fn word_edit_push(&mut self, character: char) {
        if let Some(edit) = self.word_edit.as_mut() {
            edit.current().push(character);
        }
    }

    /// 删除词条编辑弹层当前字段的最后一个字符。
    fn word_edit_backspace(&mut self) {
        if let Some(edit) = self.word_edit.as_mut() {
            edit.current().pop();
        }
    }

    /// 打开词条编辑弹层（`index` 为 `None` 表示新增）。
    pub fn open_word_edit(&mut self, index: Option<usize>) {
        let word = match index {
            Some(index) => self
                .boot
                .base
                .study_dict()
                .and_then(|dict| dict.words.get(index).cloned()),
            None => None,
        };
        self.word_edit = Some(match word {
            Some(word) => WordEditState {
                index,
                word: word.word.clone(),
                phonetic: word.phonetic0.clone(),
                translation: word
                    .trans
                    .iter()
                    .map(|item| format!("{}{}", item.pos, item.cn))
                    .collect::<Vec<_>>()
                    .join("；"),
                note: self
                    .boot
                    .base
                    .note_data
                    .get(&word.word)
                    .cloned()
                    .unwrap_or_default(),
                field: 0,
            },
            None => WordEditState {
                index: None,
                word: String::new(),
                phonetic: String::new(),
                translation: String::new(),
                note: String::new(),
                field: 0,
            },
        });
    }

    /// 保存词条编辑。
    ///
    /// 只覆盖用户在弹层里编辑的三个字段（单词 / 音标 / 释义），其余字段
    /// （例句、短语、近义词、词源、关联词、原词性、词频、id）沿用原词条——
    /// 早期实现用 `..Default::default()` 重建整个词条，改一个词就会把这些
    /// 内容永久清空。
    fn save_word_edit(&mut self) {
        let Some(edit) = self.word_edit.take() else {
            return;
        };
        let word_text = edit.word.trim().to_string();
        if word_text.is_empty() {
            self.toast(NoticeLevel::Warning, "单词不能为空");
            return;
        }
        let note = edit.note.trim().to_string();
        let Some(dict) = self.boot.base.study_dict_mut() else {
            return;
        };
        // 以原词条为基底，只替换被编辑的字段。
        let mut entry = match edit.index {
            Some(index) => dict.words.get(index).cloned(),
            None => None,
        }
        .unwrap_or_default();
        entry.word = word_text.clone();
        entry.phonetic0 = edit.phonetic.trim().to_string();
        entry.phonetic1 = edit.phonetic.trim().to_string();
        entry.trans = vec![crate::domain::types::Trans {
            // 保留原文的词性（pos），它不在弹层的编辑范围内。
            pos: edit
                .index
                .and_then(|index| dict.words.get(index))
                .and_then(|word| word.trans.first())
                .map(|trans| trans.pos.clone())
                .unwrap_or_default(),
            cn: edit.translation.trim().to_string(),
            frequency: edit
                .index
                .and_then(|index| dict.words.get(index))
                .and_then(|word| word.trans.first())
                .and_then(|trans| trans.frequency),
        }];
        match edit.index {
            Some(index) if index < dict.words.len() => dict.words[index] = entry,
            Some(_) => {}
            None => dict.words.push(entry),
        }
        dict.length = dict.words.len();
        // 笔记存在存档的 note_data 里
        if note.is_empty() {
            self.boot.base.note_data.remove(&word_text);
        } else {
            self.boot.base.note_data.insert(word_text, note);
        }
        self.persist_words();
    }

    /// 删除当前选中的词条。
    fn delete_current_word(&mut self) {
        let Some(index) = self.words_cursor_index() else {
            return;
        };
        let Some(dict) = self.boot.base.study_dict_mut() else {
            return;
        };
        if index >= dict.words.len() {
            return;
        }
        let word = dict.words.remove(index);
        dict.length = dict.words.len();
        self.boot.base.note_data.remove(&word.word);
        // 删除后更大的下标会整体前移一位，勾选必须跟着重映射，
        // 否则被勾选的词会「漂移」到别的词上。
        self.words_marked = self
            .words_marked
            .iter()
            .filter_map(|item| match item.cmp(&index) {
                std::cmp::Ordering::Less => Some(*item),
                std::cmp::Ordering::Equal => None,
                std::cmp::Ordering::Greater => Some(item - 1),
            })
            .collect();
        self.persist_words();
    }

    /// 批量标记：把勾选的词条按 `kind` 处理。
    fn apply_word_mark(&mut self, kind: crate::domain::wordbook::MarkKind) {
        let marked = self.words_marked.clone();
        if marked.is_empty() {
            self.toast(NoticeLevel::Warning, "先用空格勾选词条");
            return;
        }
        let Some(dict) = self.boot.base.study_dict() else {
            return;
        };
        let words: Vec<crate::domain::types::Word> = marked
            .iter()
            .filter_map(|index| dict.words.get(*index).cloned())
            .collect();
        match kind {
            crate::domain::wordbook::MarkKind::Mastered => {
                crate::domain::wordbook::mark_mastered(&mut self.boot.base, &words);
            }
            crate::domain::wordbook::MarkKind::Unknown => {
                crate::domain::wordbook::mark_unknown(&mut self.boot.base, &words);
            }
            crate::domain::wordbook::MarkKind::Know => {
                // 「认识」= 记一次 Good 评级 + 从错词本移除（对齐上游
                // `onWordKnow` 的 `resolveIdentifyCorrect`）。
                crate::domain::wordbook::mark_know(&mut self.boot.base, &words);
                self.rate_marked_words(&words);
            }
        }
        self.words_marked.clear();
        // 批量标记可能改写当前词典本身（错词本里「认识」会删词），
        // 词数 / 内容都可能变，缓存跟着失效。
        self.touch_words();
        self.save_dict_now();
        self.toast(
            NoticeLevel::Success,
            format!("已处理 {} 个词条", words.len()),
        );
    }

    /// 给一批词条记一次 Good 评级（写 FSRS 卡片）。
    ///
    /// 对齐上游批量标记的 `know` 分支：`ratingMap[word] = Rating.Good`。
    /// 卡片按当前设置推进到下次复习时间；没有卡片的词从零开始建卡。
    fn rate_marked_words(&mut self, words: &[Word]) {
        if words.is_empty() {
            return;
        }
        let scheduler = crate::domain::scheduler::Scheduler::new(&self.boot.settings);
        let now = timer::now_ms();
        let reviewed_at =
            chrono::DateTime::from_timestamp_millis(now).unwrap_or_else(chrono::Utc::now);
        for word in words {
            if word.word.is_empty() {
                continue;
            }
            let previous = self.boot.base.fsrs_data.get(&word.word).cloned();
            let card = scheduler.next_card(
                previous.as_ref(),
                crate::domain::types::RATING_GOOD,
                reviewed_at,
            );
            self.boot.base.fsrs_data.insert(word.word.clone(), card);
        }
    }

    /// 把当前词典复制成自定义词典（副本落在数据目录里，可以随意编辑）。
    fn copy_study_dict(&mut self) {
        let Some(dict) = self.boot.base.study_dict().cloned() else {
            return;
        };
        let name = format!("{} 副本", dict.name);
        self.create_custom_dict(&name, dict.words);
    }

    /// 打开「新建词典」的输入弹层。
    fn open_new_dict(&mut self) {
        self.edit = Some(EditState {
            target: EditTarget::DictName,
            buffer: String::new(),
        });
    }

    /// 新建一本自定义词典：词条文件落在数据目录里，并切换过去。
    fn create_custom_dict(&mut self, name: &str, words: Vec<crate::domain::types::Word>) {
        let Some(paths) = self.paths.clone() else {
            return;
        };
        match crate::domain::catalog::create_custom_dict(&paths, name, words) {
            Ok(resource) => {
                let id = resource.id_string();
                if let Ok(catalog) = crate::domain::catalog::Catalog::load(&paths) {
                    self.boot.catalog = catalog;
                }
                if let Err(err) = self.switch_study_dict(DictSelection::Interactive(&id)) {
                    self.toast(NoticeLevel::Error, format!("切换词库失败: {err}"));
                    return;
                }
                // 这里也换掉了词表，但**不用**复位排序方式：复制词典写进新文件的
                // 就是当前（可能排过序的）顺序，重新载入后页头与列表仍然一致；
                // 新建空词典则没有顺序可言。
                self.refresh_task_preview();
                self.toast(NoticeLevel::Success, format!("已新建「{name}」"));
            }
            Err(err) => self.toast(NoticeLevel::Error, format!("新建词典失败: {err}")),
        }
    }

    // ── 练习模式选择 ─────────────────────────────────────────────────────

    /// 当前练习要使用的流程。
    ///
    /// 自建流程只在 `Custom` 模式下生效（对齐上游 `getFlowIdForMode`）：
    /// `Custom` 用已启用的自建流程，没有可用流程时回退到内置 system 流程；
    /// 其余模式一律用对应的内置流程。
    fn active_flow(&self, mode: WordPracticeMode) -> crate::domain::flow::PracticeFlowConfig {
        if mode == WordPracticeMode::Custom {
            return match self.flow_store.active() {
                Some(flow) => crate::domain::flow::resolve_flow_config_or_system(&flow.config),
                None => crate::domain::flow::get_flow_config("system"),
            };
        }
        crate::domain::flow::flow_for_mode(mode)
    }

    /// 打开练习模式选择弹层，光标停在当前模式。
    pub fn open_mode_picker(&mut self) {
        let modes = practice_modes();
        let current = self.boot.settings.word_practice_mode;
        let cursor = modes.iter().position(|mode| *mode == current).unwrap_or(0);
        self.mode_picker = Some(ModePickerState { cursor });
    }

    fn move_mode_cursor(&mut self, delta: i32) {
        let total = practice_modes().len() as i32;
        if total == 0 {
            return;
        }
        let Some(picker) = self.mode_picker.as_mut() else {
            return;
        };
        let next = (picker.cursor as i32 + delta).rem_euclid(total);
        picker.cursor = next as usize;
    }

    /// 选中练习模式并保存。
    fn select_practice_mode(&mut self) {
        let Some(picker) = self.mode_picker.take() else {
            return;
        };
        let Some(mode) = practice_modes().get(picker.cursor).copied() else {
            return;
        };
        self.boot.settings.word_practice_mode = mode;
        self.save_settings_now();
        self.refresh_task_preview();
        self.toast(
            NoticeLevel::Success,
            format!(
                "练习模式：{}",
                crate::domain::constants::practice_mode_name(mode)
            ),
        );
    }

    // ── 跳组弹层 ─────────────────────────────────────────────────────────

    /// 打开跳组弹层，光标停在当前组。
    pub fn open_group_picker(&mut self) {
        // 光标是 0 基下标，必须落在实际存在的组内——词典学完时
        // `current_group()` 可能是最后一组 + 1。
        let cursor = self
            .current_group()
            .saturating_sub(1)
            .min(self.total_groups().saturating_sub(1));
        self.group_picker = Some(GroupPickerState { cursor });
    }

    fn move_group_cursor(&mut self, delta: i32) {
        let total = self.total_groups() as i32;
        if total == 0 {
            return;
        }
        let Some(picker) = self.group_picker.as_mut() else {
            return;
        };
        let next = (picker.cursor as i32 + delta).clamp(0, total - 1);
        picker.cursor = next as usize;
    }

    /// 跳到弹层选中的组并关闭弹层。
    fn select_group(&mut self) {
        let Some(picker) = self.group_picker.take() else {
            return;
        };
        self.jump_to_group(picker.cursor + 1);
    }

    // ── 快捷键编辑 ───────────────────────────────────────────────────────

    /// 打开快捷键编辑页（从设置页进入）。
    pub fn open_shortcuts(&mut self) {
        self.set_screen(Screen::Shortcuts);
        self.shortcut_cursor = 0;
        self.shortcut_capturing = false;
    }

    /// 当前光标对应的动作。
    fn current_shortcut_action(&self) -> Option<ShortcutAction> {
        ShortcutAction::ALL.get(self.shortcut_cursor).copied()
    }

    fn move_shortcut_cursor(&mut self, delta: i32) {
        let total = ShortcutAction::ALL.len() as i32;
        if total == 0 {
            return;
        }
        let next = (self.shortcut_cursor as i32 + delta).clamp(0, total - 1);
        self.shortcut_cursor = next as usize;
    }

    fn start_shortcut_capture(&mut self) {
        if self.current_shortcut_action().is_some() {
            self.shortcut_capturing = true;
        }
    }

    /// 捕获到的新键位。
    fn apply_shortcut_capture(&mut self, key: KeyEvent) {
        self.shortcut_capturing = false;
        let Some(action) = self.current_shortcut_action() else {
            return;
        };
        let Some(shortcut) = keymap::to_shortcut_key(key) else {
            self.toast(NoticeLevel::Warning, "该按键无法用作快捷键");
            return;
        };
        // 空白与退格没有意义，直接忽略
        if matches!(
            shortcut.key,
            crate::domain::shortcut::BaseKey::Space | crate::domain::shortcut::BaseKey::Backspace
        ) {
            self.toast(NoticeLevel::Warning, "该按键无法用作快捷键");
            return;
        }
        let mut map = self.shortcuts.clone();
        if let Err(message) = map.set(action, shortcut) {
            self.toast(NoticeLevel::Warning, message);
            return;
        }
        self.boot.settings.shortcut_key_map = map.to_stored();
        self.refresh_shortcuts();
        self.save_settings_now();
        self.toast(
            NoticeLevel::Success,
            format!("「{}」已绑定到 {}", action.label(), shortcut.to_upstream()),
        );
    }

    fn clear_shortcut_binding(&mut self) {
        let Some(action) = self.current_shortcut_action() else {
            return;
        };
        let mut map = self.shortcuts.clone();
        map.unbind(action);
        self.boot.settings.shortcut_key_map = map.to_stored();
        self.refresh_shortcuts();
        self.save_settings_now();
        self.toast(
            NoticeLevel::Info,
            format!("「{}」已清除绑定", action.label()),
        );
    }

    fn reset_shortcut_binding(&mut self) {
        let Some(action) = self.current_shortcut_action() else {
            return;
        };
        let mut map = self.shortcuts.clone();
        map.reset(action);
        self.boot.settings.shortcut_key_map = map.to_stored();
        self.refresh_shortcuts();
        self.save_settings_now();
    }

    fn reset_all_shortcut_bindings(&mut self) {
        let mut map = self.shortcuts.clone();
        map.reset_all();
        self.boot.settings.shortcut_key_map = map.to_stored();
        self.refresh_shortcuts();
        self.save_settings_now();
        self.toast(NoticeLevel::Success, "已恢复全部默认键位");
    }

    // ── 键位分发 ─────────────────────────────────────────────────────────

    pub fn on_key(&mut self, key: KeyEvent) {
        // 屏幕只画「终端太小」时键盘不能作用于看不见的主页：否则方向键 / Enter
        // 会静默改设置、开弹层甚至开始练习。放大窗口后按键恢复。
        if !self.interactive() {
            return;
        }
        self.last_activity = timer::now_ms();
        self.resume_after_idle();

        // 捕获键位时吞掉所有按键
        if self.shortcut_capturing {
            if key.code == KeyCode::Esc {
                self.shortcut_capturing = false;
            } else {
                self.apply_shortcut_capture(key);
            }
            return;
        }

        // 弹层优先：与遮罩、鼠标穿透、焦点让位读同一份判定
        // （`ui::hit::modal_open`），不在这里另串一遍 7 个 Option——漏一个
        // 就会让按键绕过弹层落到下层页面的键位表上。
        if crate::ui::hit::modal_open(self) {
            if let Some(action) = keymap::overlay_action(self, key) {
                self.apply_action(action);
            }
            return;
        }

        if self.screen == Screen::Practice {
            self.on_practice_key(key);
            return;
        }

        if self.screen == Screen::ArticlePractice {
            self.on_article_practice_key(key);
            return;
        }

        if let Some(action) = keymap::screen_action(self, key) {
            self.apply_action(action);
        }
    }

    /// 练习页按键：先查快捷键表，剩下的按键交给键入引擎。
    ///
    /// 快捷键表与上游 `shortcutKeyMap` 同构，动作 → 键位；
    /// TUI 专有键位（暂停计时、退出等）放在 `handle_practice_tui_key`。
    fn on_practice_key(&mut self, key: KeyEvent) {
        // 底部动作按钮：已选中时的 Enter 执行按钮，其它按键取消选中，
        // 之后的按键语义与没有按钮条时完全一样。
        if self.handle_typing_button_key(key) {
            return;
        }
        if let Some(shortcut) = keymap::to_shortcut_key(key) {
            let actions = self.shortcuts.actions_for(&shortcut);
            for action in actions {
                if self.handle_practice_shortcut(action) {
                    return;
                }
            }
        }
        if self.handle_practice_tui_key(key) {
            return;
        }
        if let Some(input) = key_to_input(&key) {
            crate::audio::play_key(&self.boot.settings);
            self.handle_typing_key(input);
            return;
        }
        // 走到这里说明键位表 / TUI 键位 / 键入都没人要这个键：裸方向键就是
        // 按钮条的选中键（键位表占用了方向键时已在上面被消费掉）。
        if let Some(direction) = buttons::plain_arrow_direction(&key) {
            self.move_typing_button(direction);
        }
    }

    /// 文章跟打页按键：与练习页走同一套分流。
    ///
    /// 顺序也是「键位表里的共用动作 → TUI 专有键位 → 跟打输入的字符」：
    /// 朗读 / 译文 / 主题三个动作和练习页**同一个键**（都从键位表取，改绑后
    /// 两边一起变）；`Ctrl+C` / `Ctrl+,` / `?` 是两页共用的 TUI 专有键位。
    /// 剩下的字符才进跟打引擎——按键表里没被这里消费的动作绝不会抢走字母、
    /// 数字与空格，跟打内容不会因为键位表里绑了 `1`~空格 而被吞掉。
    fn on_article_practice_key(&mut self, key: KeyEvent) {
        // 与练习页同一套按钮条：方向键选中、Enter 执行，其余按键让位给键入。
        if self.handle_typing_button_key(key) {
            return;
        }
        if let Some(shortcut) = keymap::to_shortcut_key(key) {
            for action in self.shortcuts.actions_for(&shortcut) {
                if self.handle_article_shortcut(action) {
                    return;
                }
            }
        }
        if self.handle_article_tui_key(key) {
            return;
        }
        self.article_typing_key(key);
        // 跟打引擎只吃字符与退格：没人要的裸方向键属于按钮条。
        if let Some(direction) = buttons::plain_arrow_direction(&key) {
            self.move_typing_button(direction);
        }
    }

    /// 处理跟打页共用的键位表动作；返回 `true` 表示该动作已消费按键。
    ///
    /// 只接两页都有的功能：练习页的「显示单词」「跳过」「收藏」「自测」
    /// 在跟打页没有对应物，落在 `_` 分支里让位给跟打输入（默认绑定的
    /// `1`/`2`/`3`/`Enter`/`Tab` 仍是普通输入或页面键，不会被吞）。
    fn handle_article_shortcut(&mut self, action: ShortcutAction) -> bool {
        use ShortcutAction::*;
        match action {
            // 朗读：练习页念单词，跟打页念当前句。
            PlayWordPronunciation => {
                self.speak_current_sentence();
                true
            }
            // 翻译：练习页切单词释义，跟打页切当前句译文。
            ToggleShowTranslate => {
                self.toggle_article_translate();
                true
            }
            ToggleTheme => {
                self.cycle_theme();
                true
            }
            _ => false,
        }
    }

    /// 跟打页的 TUI 专有键位：与练习页同名功能用同一个键。
    ///
    /// - `Ctrl+C`：保存断点并返回文章列表（练习页是保存并返回主页）；
    /// - `Ctrl+,`：暂停 / 恢复计时；
    /// - `?`：帮助（返回时回到跟打页）；
    /// - `Esc`：页面级返回。跟打页没有「显示单词」这层遮罩，`Esc` 在这里
    ///   和全站其它页面一样是返回，不占用键位表。
    fn handle_article_tui_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('?') => {
                self.open_typing_help();
                true
            }
            KeyCode::Char('c') if ctrl => {
                // 与练习页的 `Ctrl+C` 同义：先保存再离开，不是退出程序。
                self.back();
                true
            }
            KeyCode::Char(',') if ctrl => {
                self.toggle_article_pause();
                true
            }
            KeyCode::Esc => {
                self.back();
                true
            }
            _ => false,
        }
    }

    /// 切换跟打页的当前句译文（与练习页的「切换翻译」共用键位）。
    fn toggle_article_translate(&mut self) {
        if let Some(practice) = self.article_practice.as_mut() {
            practice.show_translate = !practice.show_translate;
        }
    }

    /// 暂停 / 恢复跟打计时（与练习页的「暂停计时」共用键位）。
    ///
    /// 跟打没有 `timer` 的分段状态，只有一个累计毫秒数：暂停时
    /// `on_tick` 不再累加，同时把 tick 基准推到当前时刻，恢复后的第一次
    /// tick 不会把暂停的整段时长算进 `spend`。
    fn toggle_article_pause(&mut self) {
        let Some(practice) = self.article_practice.as_mut() else {
            return;
        };
        practice.paused = !practice.paused;
        let paused = practice.paused;
        if paused {
            self.toast(NoticeLevel::Info, crate::domain::i18n::tr("timer_paused"));
        } else {
            self.toast(
                NoticeLevel::Success,
                crate::domain::i18n::tr("timer_resume"),
            );
        }
        self.last_timer_tick = timer::now_ms();
    }

    /// 收藏 / 取消收藏当前词，返回给用户看的反馈文案。
    ///
    /// 收藏是「按了键画面上什么都没变」的典型：收藏表存在 `dict.json` 里，
    /// 练习页既不会推进到下一个词、也不改任何可见状态。这里返回一条 Toast，
    /// 由调用方弹出来，让「收藏 / 取消收藏」当场可确认；单词上方的「★ 已收藏」
    /// 徽标由渲染层读取同一个 `is_collect` 状态，两者不会各说一套。
    fn toggle_current_word_collect(&mut self) -> Option<(NoticeLevel, String)> {
        let session = self.session.as_mut()?;
        let word = session.current_word().word;
        if word.is_empty() {
            return None;
        }
        session.toggle_collect(&mut self.boot.base);
        let collected = session.is_collect(&self.boot.base);
        Some(if collected {
            (NoticeLevel::Success, format!("已收藏「{word}」"))
        } else {
            (NoticeLevel::Info, format!("已取消收藏「{word}」"))
        })
    }

    /// 处理练习页的快捷键动作；返回 `true` 表示该动作已消费按键。
    fn handle_practice_shortcut(&mut self, action: ShortcutAction) -> bool {
        use ShortcutAction::*;
        match action {
            ShowWord => {
                if let Some(session) = self.session.as_mut() {
                    session.show_word(&mut self.boot.base, &mut self.stat);
                }
                true
            }
            Ignore => {
                self.skip_word();
                true
            }
            ToggleCollect => {
                if let Some((level, message)) = self.toggle_current_word_collect() {
                    self.toast(level, message);
                }
                true
            }
            CollectToDict => {
                self.open_collect_picker();
                true
            }
            ToggleSimple => {
                if let Some(session) = self.session.as_mut() {
                    session.toggle_word_simple_for_current(&mut self.boot.base);
                }
                self.typing.reset();
                self.advance_word(false);
                true
            }
            ToggleShowTranslate => {
                if let Some(session) = self.session.as_mut() {
                    session.toggle_translate();
                }
                true
            }
            ToggleDictation => {
                if let Some(session) = self.session.as_mut() {
                    session.toggle_dictation();
                }
                true
            }
            ToggleToolbar => {
                self.show_toolbar = !self.show_toolbar;
                true
            }
            TogglePanel => {
                self.show_panel = !self.show_panel;
                true
            }
            RandomWrite => {
                if let Some(session) = self.session.as_mut() {
                    session.random_write(&mut self.rng);
                }
                self.typing.reset();
                self.after_advance();
                true
            }
            Next => {
                self.advance_word(false);
                true
            }
            Previous => {
                self.prev_word();
                true
            }
            NextStep => {
                self.skip_step();
                true
            }
            RepeatChapter => {
                self.repeat_current_group();
                true
            }
            PreviousChapter => {
                self.shift_group(-1);
                true
            }
            NextChapter => {
                self.shift_group(1);
                true
            }
            DictationChapter => {
                self.dictate_current_group();
                true
            }
            ToggleConciseMode => {
                self.toggle_concise_mode();
                true
            }
            ToggleTheme => {
                self.cycle_theme();
                true
            }
            KnowWord => self.is_identify() && self.identify_know(),
            UnknownWord => self.is_identify() && self.identify_unknown(),
            MasteredWord => self.is_identify() && self.identify_mastered(),
            SelfTestingChooseA => self.identify_choose(0),
            SelfTestingChooseB => self.identify_choose(1),
            SelfTestingChooseC => self.identify_choose(2),
            SelfTestingChooseD => self.identify_choose(3),
            // 播放单词发音：走键位表，用户改绑后新键位同样生效。
            PlayWordPronunciation => {
                self.pronounce_current_word();
                true
            }
            _ => false,
        }
    }

    /// 朗读当前单词（手动：练习页 `Ctrl+P`）。
    fn pronounce_current_word(&mut self) {
        if let Some(word) = self
            .session
            .as_ref()
            .map(|session| session.current_word().word)
            .filter(|word| !word.is_empty())
        {
            crate::audio::pronounce(&self.boot.settings, &word);
        }
    }

    /// 新词出现时自动朗读当前词。
    ///
    /// 对齐上游 `TypeWord.playWord`：单词变化或同词重置时朗读，是否出声由
    /// `word_sound` 控制；默写阶段不朗读（见
    /// [`crate::domain::session::PracticeSession::auto_pronounce_word`]）。
    fn auto_pronounce_current_word(&self) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let Some(word) = session.auto_pronounce_word() else {
            return;
        };
        crate::audio::pronounce(&self.boot.settings, word);
    }

    /// 朗读单词测试当前题的答案词（进入题目 / 切题自动触发，或 `Ctrl+P`）。
    fn word_test_speak(&self) {
        let Some(word) = self.word_test.as_ref().and_then(WordTestState::answer_word) else {
            return;
        };
        crate::audio::pronounce(&self.boot.settings, word);
    }

    /// TUI 专有键位：上游没有对应动作，或功能尚未实现。
    fn handle_practice_tui_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('?') => {
                self.open_typing_help();
                true
            }
            // 暂停计时：上游没有手动暂停，这是 TUI 专有键位
            KeyCode::Char(',') if ctrl => {
                self.toggle_practice_pause();
                true
            }
            // 例句 / 词源开关：上游该键位是「编辑文章」
            KeyCode::Char('e') if ctrl => {
                self.show_meta = !self.show_meta;
                true
            }
            // 编辑当前词的笔记：上游在练习页内联编辑，TUI 用输入弹层
            KeyCode::Char('o') if ctrl => {
                let note = self
                    .session
                    .as_ref()
                    .map(|session| session.current_word().word)
                    .and_then(|word| self.boot.base.note_data.get(&word).cloned())
                    .unwrap_or_default();
                self.edit = Some(EditState {
                    target: EditTarget::Note,
                    buffer: note,
                });
                true
            }
            KeyCode::Char('c') if ctrl => {
                self.save_and_leave_practice();
                true
            }
            _ => false,
        }
    }

    /// 打开键入练习中的整屏帮助；返回时由 `help_back` 回到对应练习页。
    fn open_typing_help(&mut self) {
        self.reset_help_state();
        self.set_screen(Screen::Help);
    }

    /// 暂停 / 恢复练习计时（练习页 `Ctrl+,` 与底部「暂停」按钮共用）。
    fn toggle_practice_pause(&mut self) {
        if self.stat.timer_paused {
            timer::resume(&mut self.stat, timer::now_ms());
            self.toast(
                NoticeLevel::Success,
                crate::domain::i18n::tr("timer_resume"),
            );
        } else {
            timer::pause(&mut self.stat, "manual", timer::now_ms());
            self.toast(NoticeLevel::Info, crate::domain::i18n::tr("timer_paused"));
        }
    }

    /// 保存本轮进度与词典，然后回主页（练习页 `Ctrl+C` 与底部「返回」按钮共用）。
    fn save_and_leave_practice(&mut self) {
        self.save_practice_now();
        self.save_dict_now();
        self.leave_practice();
    }

    fn toggle_setting_bool(&mut self, key: &str) {
        let Some(field) = BoolSetting::from_key(key) else {
            return;
        };
        let settings = &mut self.boot.settings;
        let value = !field.get(settings);
        field.set(settings, value);
    }

    // ── 高级 FSRS 页 ─────────────────────────────────────────────────────

    /// 「高级 FSRS」页当前选中的行。
    pub fn adv_fsrs_row(&self) -> AdvFsrsRow {
        AdvFsrsRow::ALL
            .get(self.adv_fsrs_cursor)
            .copied()
            .unwrap_or(AdvFsrsRow::Retention)
    }

    pub(crate) fn move_adv_fsrs_cursor(&mut self, delta: i32) {
        let last = AdvFsrsRow::ALL.len() as i32 - 1;
        let next = (self.adv_fsrs_cursor as i32 + delta).clamp(0, last);
        self.adv_fsrs_cursor = next as usize;
    }

    /// 触发第 `index` 行：键盘 Enter / 空格与鼠标第二次点击共用。
    pub(crate) fn activate_adv_fsrs(&mut self, index: usize) {
        let Some(row) = AdvFsrsRow::ALL.get(index).copied() else {
            return;
        };
        self.adv_fsrs_cursor = index;
        match row {
            AdvFsrsRow::Retention | AdvFsrsRow::MaximumInterval => {
                let target = if row == AdvFsrsRow::Retention {
                    EditTarget::Retention
                } else {
                    EditTarget::MaximumInterval
                };
                self.edit = Some(EditState {
                    target,
                    buffer: self.setting_number_value(target).to_string(),
                });
            }
            AdvFsrsRow::EnableFuzz => {
                let enabled = {
                    let parameters = &mut self.boot.settings.fsrs_parameters;
                    parameters.enable_fuzz = !parameters.enable_fuzz;
                    parameters.enable_fuzz
                };
                self.save_settings_now();
                self.toast(
                    NoticeLevel::Info,
                    format!("间隔抖动 fuzz：{}", if enabled { "开启" } else { "关闭" }),
                );
            }
            AdvFsrsRow::EnableShortTerm => {
                let enabled = {
                    let parameters = &mut self.boot.settings.fsrs_parameters;
                    parameters.enable_short_term = !parameters.enable_short_term;
                    parameters.enable_short_term
                };
                self.save_settings_now();
                self.toast(
                    NoticeLevel::Info,
                    format!("短期调度：{}", if enabled { "开启" } else { "关闭" }),
                );
            }
            AdvFsrsRow::Weight(index) => {
                self.edit = Some(EditState {
                    target: EditTarget::Weight(index),
                    buffer: weight_text(self.adv_fsrs_weight(index)),
                });
            }
            AdvFsrsRow::Reset => {
                self.confirm = Some(ConfirmState::new(
                    confirm_message(ConfirmAction::ResetFsrs),
                    ConfirmAction::ResetFsrs,
                ));
            }
        }
    }

    /// 调度器实际使用的目标留存率。
    ///
    /// `(0, 1)` 之外的值会被 `Fsrs::new` 回退成 0.9（手改 `setting.json` 写成
    /// `95` 这种百分数时就是这种情况）；界面显示生效值，避免「填 95、显示
    /// 9500%、实际按 90% 算」三处不一致。
    pub fn fsrs_request_retention(&self) -> f64 {
        let value = self.boot.settings.fsrs_parameters.request_retention;
        if value > 0.0 && value < 1.0 {
            value
        } else {
            0.9
        }
    }

    /// 调度器实际使用的最大间隔（天）：`Fsrs::new` 把 1 ~ 36500 之外的值
    /// 统一夹到 36500（手改 `setting.json` 写成 `1e300` 时就是这种情况），
    /// 界面显示生效值，与实际调度用的上限一致。
    pub fn fsrs_maximum_interval(&self) -> f64 {
        let value = self.boot.settings.fsrs_parameters.maximum_interval;
        if value >= 1.0 {
            value.min(crate::domain::fsrs::MAX_INTERVAL_DAYS)
        } else {
            crate::domain::fsrs::MAX_INTERVAL_DAYS
        }
    }

    /// 权重行的当前值（显示与编辑预填共用）：调度器实际使用的迁移后权重。
    ///
    /// 直接读 `w` 会拿到未迁移的原始值（19 项存档的 `w[20]` 缺失、补 0；
    /// 17 项存档的 `w[4]` 还是迁移前的 6.4133），与 `Fsrs::new` 实际调度的
    /// 参数不一致；打开某行直接回车就会把显示值写回存档，悄悄改掉调度。
    pub fn adv_fsrs_weight(&self, index: usize) -> f64 {
        crate::domain::fsrs::effective_w(&self.boot.settings.fsrs_parameters)
            .get(index)
            .copied()
            .unwrap_or(0.0)
    }

    /// 把输入框里的文本写进 `w[index]`，按与调度器同源的区间夹取。
    ///
    /// 权重先按上游 `migrateParameters` 迁移成 21 项（17 / 19 项补齐尾部，
    /// 其它长度整组回退默认）。写之前迁移一次：否则 17 / 19 项的存档一改某个
    /// 权重就会把其余项丢掉，与调度器实际使用的迁移结果对不上。
    fn apply_weight_text(&mut self, index: usize, text: &str) {
        if index >= AdvFsrsRow::WEIGHT_COUNT {
            return;
        }
        let parsed = text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite());
        let Some(parsed) = parsed else {
            self.toast(NoticeLevel::Warning, "请输入数字：如 0.212");
            return;
        };
        if self.boot.settings.fsrs_parameters.w.len() != AdvFsrsRow::WEIGHT_COUNT {
            // 与显示 / 调度同一个迁移入口，改一项时其余项保留生效值。
            let migrated = crate::domain::fsrs::effective_w(&self.boot.settings.fsrs_parameters);
            self.boot.settings.fsrs_parameters.w = migrated;
        }
        let bounds = crate::domain::fsrs::weight_bounds(&self.boot.settings.fsrs_parameters, index);
        let clamped = parsed.clamp(bounds.0, bounds.1);
        // 落盘的是归一后的值：显示 / 预填本来就只有 6 位小数，不归一的话
        // 「打开这一行再直接回车」会把多出来的位数悄悄舍掉。
        self.boot.settings.fsrs_parameters.w[index] = normalize_weight(clamped);
        self.save_settings_now();
        if (clamped - parsed).abs() > f64::EPSILON {
            self.toast(
                NoticeLevel::Warning,
                format!(
                    "w[{index}] 已夹取到 {} ~ {}",
                    weight_text(bounds.0),
                    weight_text(bounds.1)
                ),
            );
        }
    }

    /// 恢复默认 FSRS 参数：只覆盖 `fsrsParameters`，其它设置与学习记录不动。
    fn reset_fsrs_parameters(&mut self) {
        self.boot.settings.fsrs_parameters = crate::domain::types::FsrsParameters::default();
        self.save_settings_now();
        self.toast(NoticeLevel::Success, "已恢复默认 FSRS 参数");
    }

    pub fn setting_number_value(&self, target: EditTarget) -> i64 {
        let settings = &self.boot.settings;
        match target {
            // 用 `Dict::per_day()` 而不是原始字段：它会把每日词数夹到
            // 词库词数以内，与主页「每日目标」显示的是同一个值。
            // 早期实现读原始字段，于是词库词数变少后设置页显示 100、
            // 主页显示 12，两处对不上。
            EditTarget::PerDay => self
                .boot
                .base
                .study_dict()
                .map(|dict| dict.per_day() as i64)
                .unwrap_or(DEFAULT_PER_DAY as i64),
            // 显示**生效值**：手改 `setting.json` 写成 10 以上时，任务按上限
            // 10 生成；主列表若显示原始值（如 50），就会出现「显示 50、实际
            // 按 10 复习」的两套口径。编辑预填也走这里，预填的就是生效值。
            EditTarget::Ratio => effective_review_ratio(&self.boot.settings),
            EditTarget::Repeat => settings.repeat_count,
            EditTarget::RepeatCustom => settings.repeat_custom_count.unwrap_or(1),
            EditTarget::WaitMs => settings.wait_time_for_change_word,
            EditTarget::SpaceCooldown => settings.space_cooldown_time,
            EditTarget::EasyLimit => settings.fsrs_easy_limit,
            EditTarget::GoodLimit => settings.fsrs_good_limit,
            EditTarget::HardLimit => settings.fsrs_hard_limit,
            // 与高级 FSRS 页一样显示**生效值**：手改 `setting.json` 写成 `95`
            // 这类区间外的数时，调度器按回退后的 0.9 走，主列表若显示原始值
            // 会出现「9500%」而子页显示 90% 的两套口径。编辑预填也走这里，
            // 于是预填的就是调度实际使用的值。
            EditTarget::Retention => (self.fsrs_request_retention() * 100.0).round() as i64,
            EditTarget::Note => 0,
            EditTarget::WordSoundSpeed => (settings.word_sound_speed * 100.0).round() as i64,
            EditTarget::DictName => 0,
            EditTarget::MaximumInterval => self.fsrs_maximum_interval().round() as i64,
            // 权重是浮点，只经 `edit_save` 的浮点分支修改；这里不会用到。
            EditTarget::Weight(_) => 0,
        }
    }

    fn apply_number_value(&mut self, target: EditTarget, value: i64) {
        // 区间只在 `EditTarget::range` 里定义一次：这里按它夹取，
        // `docs/settings.md` 的「可选值 / 范围」列也由它生成（issue #34）。
        let value = match target.range() {
            Some((min, max)) => value.clamp(min, max),
            None => value,
        };
        match target {
            EditTarget::PerDay => {
                if let Some(dict) = self.boot.base.study_dict_mut() {
                    let max = dict.words.len().max(1) as i64;
                    dict.per_day_study_number = value.clamp(1, max) as usize;
                }
                self.save_dict_now();
            }
            _ => {
                let settings = &mut self.boot.settings;
                match target {
                    EditTarget::Ratio => settings.word_review_ratio = value,
                    EditTarget::Repeat => settings.repeat_count = value,
                    EditTarget::RepeatCustom => settings.repeat_custom_count = Some(value),
                    EditTarget::WaitMs => settings.wait_time_for_change_word = value,
                    EditTarget::SpaceCooldown => settings.space_cooldown_time = value,
                    EditTarget::EasyLimit => settings.fsrs_easy_limit = value,
                    EditTarget::GoodLimit => settings.fsrs_good_limit = value,
                    EditTarget::HardLimit => settings.fsrs_hard_limit = value,
                    EditTarget::Retention => {
                        settings.fsrs_parameters.request_retention = (value as f64) / 100.0
                    }
                    EditTarget::MaximumInterval => {
                        settings.fsrs_parameters.maximum_interval = value as f64
                    }
                    EditTarget::PerDay => {}
                    EditTarget::Note => {}
                    EditTarget::WordSoundSpeed => {
                        settings.word_sound_speed = (value as f64) / 100.0
                    }
                    EditTarget::DictName => {}
                    // 权重走 `edit_save` 的浮点分支（`apply_weight_text`）。
                    EditTarget::Weight(_) => {}
                }
                self.save_settings_now();
            }
        }
        self.refresh_task_preview();
    }

    // ── 定时器 ───────────────────────────────────────────────────────────

    pub fn on_tick(&mut self, now: i64) {
        if self.toasts.iter().all(|toast| toast.until <= now) {
            self.toasts.clear();
        }

        // 文章跟打页也要计时：早期实现的计时分支只在 `Screen::Practice` 下
        // 运行，文章页的 `spend` 从未被写入，用时与统计恒为 0。
        if self.screen == Screen::ArticlePractice && self.article_practice.is_some() {
            // 暂停期间不累计时长，但要把 tick 基准推到当前时刻：恢复后的
            // 第一次 tick 不能把暂停的整段时长一次算进来。
            let paused = self
                .article_practice
                .as_ref()
                .is_some_and(|practice| practice.paused);
            if now - self.last_timer_tick >= 1000 {
                self.last_timer_tick = now;
                if !paused {
                    let mut crossed_periodic_mark = false;
                    if let Some(practice) = self.article_practice.as_mut() {
                        practice.spend += 1000;
                        // 每 30 秒整点兜底保存一次，防止进程被直接杀掉时丢掉整段进度。
                        crossed_periodic_mark = practice.spend % 30_000 == 0;
                    }
                    if crossed_periodic_mark {
                        self.schedule_article_save();
                    }
                }
            }
        }

        // 单词测试页同理：它没有练习会话，用时单独记。
        if self.screen == Screen::WordTest
            && self.word_test.is_some()
            && now - self.last_timer_tick >= 1000
        {
            self.last_timer_tick = now;
            self.word_test_spend += 1000;
        }

        if self.screen == Screen::Practice && self.session.is_some() {
            if now - self.last_timer_tick >= 1000 {
                self.last_timer_tick = now;
                let spend_before = self.stat.spend;
                timer::tick(&mut self.stat, self.last_activity, now);
                // 只在本次 tick 真的累计了时长且恰好跨过 30 秒整数倍时调度，
                // 避免暂停在整数倍处时每个 tick 重复请求防抖保存。
                if should_schedule_periodic_save(spend_before, self.stat.spend) {
                    self.schedule_practice_save();
                }
            }
            if let Some((target, practice_type, is_word_masked, show_word_result)) =
                self.typing_context_parts()
            {
                let settings = self.typing_settings();
                let ctx = TypingContext {
                    target: &target,
                    practice_type,
                    is_word_masked,
                    show_word_result,
                    settings: &settings,
                };
                let events = self.typing.on_tick(&ctx, now);
                if !events.is_empty() {
                    self.handle_typing_events(events);
                }
            }
        }

        if let Some(deadline) = self.pending_practice_save
            && now >= deadline
        {
            self.save_practice_now();
        }

        if let Some(deadline) = self.pending_article_save
            && now >= deadline
        {
            self.save_article_practice_now();
        }
    }

    // ── 渲染与主循环 ─────────────────────────────────────────────────────

    pub fn render(&self, frame: &mut Frame) {
        crate::ui::render(self, frame);
    }

    pub fn run(mut self) -> Result<()> {
        install_panic_hook();
        logging::info("进入 TUI：备用屏幕 + 鼠标捕获");
        let mut terminal = ratatui::init();
        let _ = execute!(std::io::stdout(), EnableMouseCapture);
        let result = self.event_loop(&mut terminal);
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
        ratatui::restore();
        match &result {
            Ok(()) => logging::info("TUI 已退出，终端已恢复"),
            Err(err) => logging::error(format!("TUI 异常退出: {err:#}")),
        }
        result
    }

    fn event_loop(&mut self, terminal: &mut ratatui::DefaultTerminal) -> Result<()> {
        loop {
            terminal.draw(|frame| self.render(frame))?;
            self.on_tick(timer::now_ms());
            // 键盘焦点导航按布局算几何：先同步终端区域再处理事件。
            // `set_viewport` 在尺寸变化时会把滚动偏移夹回新上限。
            self.set_viewport(terminal_area());
            if self.quit {
                break;
            }
            if event::poll(Duration::from_millis(100))? {
                // 一次 poll 最多处理 64 个事件再重绘，避免鼠标移动事件触发高频重绘。
                let mut drained = 0usize;
                loop {
                    match event::read()? {
                        Event::Key(key) if key.kind == KeyEventKind::Press => self.on_key(key),
                        Event::Mouse(mouse) => self.on_mouse(mouse, terminal_area()),
                        Event::Resize(_, _) => {
                            // 缩放后立刻同步尺寸，后面的按键不再按旧布局算焦点。
                            self.set_viewport(terminal_area());
                        }
                        _ => {}
                    }
                    drained += 1;
                    if drained >= 64 || !event::poll(Duration::from_millis(0))? {
                        break;
                    }
                }
            }
        }
        self.save_all();
        Ok(())
    }
}

fn practice_modes() -> [WordPracticeMode; 10] {
    crate::domain::constants::PRACTICE_MODES
}

fn key_to_input(key: &KeyEvent) -> Option<KeyInput> {
    if key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT) {
        return None;
    }
    match key.code {
        KeyCode::Backspace => Some(KeyInput::Backspace),
        KeyCode::Char(' ') => Some(KeyInput::Space),
        KeyCode::Char(character) => Some(KeyInput::Char(character)),
        _ => None,
    }
}

fn terminal_area() -> ratatui::layout::Rect {
    ratatui::crossterm::terminal::size()
        .map(|(width, height)| ratatui::layout::Rect::new(0, 0, width, height))
        .unwrap_or(ratatui::layout::Rect::new(0, 0, 80, 24))
}

/// 包在启动时安装的崩溃报告钩子外面：先恢复终端，再让 crash 模块写报告。
///
/// 只做「恢复终端 + 转交」，报告内容与回车等待都在 crate::crash 里，
/// 这样进入 TUI 之前发生的 panic 同样有报告。
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
        ratatui::restore();
        default_hook(info);
    }));
}

pub fn run(paths: Paths, cli: Cli) -> Result<()> {
    let app = App::bootstrap(paths, cli)?;
    if let Some(fatal) = &app.fatal {
        logging::error(format!("启动失败: {fatal}"));
        anyhow::bail!("{fatal}");
    }
    app.run()
}

/// 供测试使用：不进入终端，直接创建应用。
///
/// 会顺手把朗读静音：练习页现在换词即自动朗读，不静音的话 `cargo test`
/// 会真的启动系统 TTS 念出几十个单词。测试可以再用
/// [`crate::audio::record_speech`] 记录朗读内容做断言。
pub fn build_for_test(paths: Paths, cli: Cli) -> Result<App> {
    crate::audio::mute_speech();
    App::bootstrap(paths, cli)
}

/// 按自然日聚合已持久化的学习记录：day → (spend, new, review, wrong)。
pub fn aggregate_stats(base: &BaseState) -> Vec<(String, i64, usize, usize, usize)> {
    crate::domain::statistics::daily_totals(base)
        .into_iter()
        .map(|(day, totals)| {
            (
                day.format("%Y-%m-%d").to_string(),
                totals.spend,
                totals.new_words,
                totals.review,
                totals.wrong,
            )
        })
        .collect()
}

/// 练习计时是否在本次 tick 跨过了 30 秒整数倍（用于周期保存）。
fn should_schedule_periodic_save(previous_spend: i64, spend: i64) -> bool {
    spend != previous_spend && spend > 0 && spend % 30_000 == 0
}

#[cfg(test)]
mod tests {
    use super::{AdvFsrsRow, should_schedule_periodic_save, weight_label, weight_text};

    #[test]
    fn periodic_save_triggers_only_when_spend_advances() {
        assert!(should_schedule_periodic_save(29_000, 30_000));
        assert!(should_schedule_periodic_save(59_000, 60_000));
        // 暂停/空闲时 spend 不变，不应反复调度。
        assert!(!should_schedule_periodic_save(30_000, 30_000));
        // 非整数倍不触发。
        assert!(!should_schedule_periodic_save(30_000, 31_000));
        assert!(!should_schedule_periodic_save(0, 0));
    }

    /// 行表是「4 个数值 / 开关 + 21 个权重 + 1 个重置」，且权重必须按
    /// `Weight(0)..Weight(20)` 连续排列：界面的行号、`w[n]` 文案与
    /// `adv_fsrs_weight(n)` 三处全靠这个顺序对齐。
    #[test]
    fn adv_fsrs_rows_cover_every_weight_in_order() {
        let rows = AdvFsrsRow::ALL;
        assert_eq!(rows.len(), 4 + AdvFsrsRow::WEIGHT_COUNT + 1);
        assert_eq!(rows[0], AdvFsrsRow::Retention);
        assert_eq!(rows[1], AdvFsrsRow::MaximumInterval);
        assert_eq!(rows[2], AdvFsrsRow::EnableFuzz);
        assert_eq!(rows[3], AdvFsrsRow::EnableShortTerm);
        for index in 0..AdvFsrsRow::WEIGHT_COUNT {
            assert_eq!(rows[4 + index], AdvFsrsRow::Weight(index));
        }
        assert_eq!(rows[rows.len() - 1], AdvFsrsRow::Reset);
        for index in 0..AdvFsrsRow::WEIGHT_COUNT {
            let label = AdvFsrsRow::Weight(index).label();
            assert!(label.starts_with(&format!("w[{index}]")), "{label}");
            assert_ne!(weight_label(index), "未知权重", "w[{index}] 缺少含义");
        }
    }

    /// 权重文本最多 6 位小数、去掉末尾 0；显示与编辑预填共用同一份格式，
    /// 否则一打开输入框再保存就会悄悄改掉精度。
    #[test]
    fn weight_text_keeps_precision_without_trailing_zeros() {
        assert_eq!(weight_text(0.212), "0.212");
        assert_eq!(weight_text(1.8729), "1.8729");
        assert_eq!(weight_text(0.001), "0.001");
        assert_eq!(weight_text(1.0), "1");
        assert_eq!(weight_text(0.0), "0");
        assert_eq!(weight_text(f64::NAN), "0");
        assert_eq!(weight_text(f64::INFINITY), "0");
    }
}
