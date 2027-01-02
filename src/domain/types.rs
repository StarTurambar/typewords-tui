//! 领域数据类型。
//!
//! 字段名与 Web 端存档（JSON）保持一致，便于将来与网页版数据互通：
//! - 大部分结构使用 camelCase 序列化（与前端对象属性一致）
//! - `Card` 使用 ts-fsrs 的 snake_case 字段名

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::domain::constants::{
    DICT_ARTICLE_COLLECT, DICT_WORD_COLLECT, DICT_WORD_KNOWN, DICT_WORD_WRONG, SIMPLE_WORDS,
};
use crate::domain::flow::PracticeFlowCursor;

// ── 整数枚举（与 Web 的数值一致）────────────────────────────────────────────

macro_rules! int_enum {
    ($name:ident { $($variant:ident = $value:expr),+ $(,)? }) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
        pub enum $name { $($variant),+ }

        impl Default for $name {
            /// 约定：数值 0 的变体就是该枚举的默认值。
            fn default() -> Self {
                Self::from_i32(0).expect("整数枚举总有值为 0 的变体")
            }
        }

        impl $name {
            pub fn as_i32(self) -> i32 {
                match self { $(Self::$variant => $value),+ }
            }

            pub fn from_i32(value: i32) -> Option<Self> {
                match value { $($value => Some(Self::$variant),)+ _ => None }
            }

            pub fn all() -> Vec<Self> {
                vec![$(Self::$variant),+]
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_i32(self.as_i32())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = i32::deserialize(deserializer)?;
                Self::from_i32(value).ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        "无效的 {} 值: {}",
                        stringify!($name),
                        value
                    ))
                })
            }
        }
    };
}

int_enum!(WordPracticeMode {
    System = 0,
    Free = 1,
    IdentifyOnly = 2,
    DictationOnly = 3,
    ListenOnly = 4,
    Shuffle = 5,
    Review = 6,
    ShuffleWordsTest = 7,
    ReviewWordsTest = 8,
    Custom = 9,
});

int_enum!(WordPracticeType {
    FollowWrite = 0,
    Spell = 1,
    Identify = 2,
    Listen = 3,
    Dictation = 4,
});

int_enum!(WordPracticeStage {
    FollowWriteNewWord = 0,
    IdentifyNewWord = 1,
    ListenNewWord = 2,
    DictationNewWord = 3,
    FollowWriteReview = 4,
    IdentifyReview = 5,
    ListenReview = 6,
    DictationReview = 7,
    Shuffle = 12,
    Complete = 13,
});

/// FSRS 评级（与 ts-fsrs 的 Rating 一致）。
pub type Rating = u8;
pub const RATING_AGAIN: Rating = 1;
pub const RATING_HARD: Rating = 2;
pub const RATING_GOOD: Rating = 3;
pub const RATING_EASY: Rating = 4;

/// FSRS 卡片状态（与 ts-fsrs 的 State 一致）。
pub const CARD_STATE_NEW: u8 = 0;
pub const CARD_STATE_LEARNING: u8 = 1;
pub const CARD_STATE_REVIEW: u8 = 2;
pub const CARD_STATE_RELEARNING: u8 = 3;

// ── 通用反序列化助手 ───────────────────────────────────────────────────────

fn flex_string(value: serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text,
        serde_json::Value::Number(number) => number.to_string(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn deserialize_flex_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    Ok(flex_string(serde_json::Value::deserialize(deserializer)?))
}

fn deserialize_opt_flex_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Null => Ok(None),
        value => Ok(Some(flex_string(value))),
    }
}

// ── 单词 ───────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct WordSubContent {
    /// 英文内容
    pub c: String,
    /// 中文说明
    pub cn: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Trans {
    pub pos: String,
    pub cn: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Syno {
    pub pos: String,
    pub cn: String,
    pub ws: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct RelGroup {
    pub pos: String,
    pub words: Vec<WordSubContent>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct RelWords {
    pub root: String,
    pub rels: Vec<RelGroup>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Etymology {
    /// 标题
    pub t: String,
    /// 描述
    pub d: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Word {
    #[serde(default, deserialize_with = "deserialize_opt_flex_string")]
    pub id: Option<String>,
    pub custom: bool,
    pub word: String,
    pub phonetic0: String,
    pub phonetic1: String,
    pub trans: Vec<Trans>,
    pub sentences: Vec<WordSubContent>,
    pub phrases: Vec<WordSubContent>,
    pub synos: Vec<Syno>,
    pub rel_words: RelWords,
    pub etymology: Vec<Etymology>,
}

impl Word {
    pub fn new(word: impl Into<String>) -> Self {
        Self {
            word: word.into(),
            ..Default::default()
        }
    }

    /// 小写单词，用于忽略大小写比较与在忽略列表中的查找。
    pub fn lower(&self) -> String {
        self.word.to_lowercase()
    }

    /// 是否包含任何可练习的内容（用于过滤空词条）。
    pub fn is_usable(&self) -> bool {
        !self.word.trim().is_empty()
    }

    /// 拼接所有中文释义（出题相似度计算用）。
    pub fn trans_joined(&self) -> String {
        self.trans.iter().map(|item| item.cn.as_str()).collect()
    }

    pub fn phonetic(&self, uk: bool) -> &str {
        if uk { &self.phonetic0 } else { &self.phonetic1 }
    }
}

// ── 统计 ───────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Statistics {
    /// 开始时间（毫秒）
    pub start_date: i64,
    /// 花费时间（毫秒）
    pub spend: i64,
    pub total: usize,
    #[serde(rename = "new")]
    pub new_words: usize,
    pub review: usize,
    pub wrong: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 本日实际学习时间片段，每项为 [startMs, endMs]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segments: Option<Vec<[i64; 2]>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_role: Option<String>,
}

// ── FSRS 卡片 ──────────────────────────────────────────────────────────────

/// 与 ts-fsrs 的 Card 序列化格式一致（字段为 snake_case）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Card {
    pub due: DateTime<Utc>,
    pub stability: f64,
    pub difficulty: f64,
    #[serde(default)]
    pub elapsed_days: f64,
    #[serde(default)]
    pub scheduled_days: f64,
    #[serde(default)]
    pub learning_steps: f64,
    #[serde(default)]
    pub reps: u32,
    #[serde(default)]
    pub lapses: u32,
    #[serde(default)]
    pub state: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_review: Option<DateTime<Utc>>,
}

impl Default for Card {
    fn default() -> Self {
        Self {
            due: Utc::now(),
            stability: 0.0,
            difficulty: 0.0,
            elapsed_days: 0.0,
            scheduled_days: 0.0,
            learning_steps: 0.0,
            reps: 0,
            lapses: 0,
            state: CARD_STATE_NEW,
            last_review: None,
        }
    }
}

// ── 词典 ───────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Dict {
    #[serde(deserialize_with = "deserialize_flex_string")]
    pub id: String,
    #[serde(alias = "en_name")]
    pub en_name: String,
    pub name: String,
    pub description: String,
    pub url: String,
    pub length: usize,
    pub category: String,
    pub tags: Vec<String>,
    pub translate_language: String,
    pub language: String,
    pub last_learn_index: usize,
    pub per_day_study_number: usize,
    pub words: Vec<Word>,
    pub articles: Vec<serde_json::Value>,
    pub statistics: Vec<Statistics>,
    /// 单词结算时随统计一起写入。比它旧的断点即使没删掉也不能再用。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tui_practice_generation: Option<u64>,
    pub custom: bool,
    pub system: bool,
    pub source_id: String,
    pub complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// 词典学习进度：分子与分母来自同一个口径。
///
/// 早期实现分成两套：百分比用 `length.max(words.len())`，`N / M 词` 用
/// [`Dict::effective_length`]。`length` 比实际词表大时（词库目录元数据
/// 过旧、导入外部词库、手工裁剪词条文件）同一屏上的百分比与词数会互相
/// 矛盾，结算推进的「学完判定」也会因为假分母永远到不了。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DictProgress {
    /// 已学词数：`last_learn_index` 夹在 `[0, total]`。
    pub learned: usize,
    /// 有效词数（[`Dict::effective_length`]），即进度分母。
    pub total: usize,
    /// 词典是否已学完（结算推进到词表末尾时置位）。
    pub complete: bool,
}

impl DictProgress {
    /// 百分比：已学完固定 100，否则 `learned / total` 四舍五入。
    pub fn percent(self) -> u32 {
        if self.complete {
            return 100;
        }
        percent_of(self.learned, self.total)
    }
}

/// `done / total` 的整数百分比（四舍五入）；`total == 0` 时记 0。
///
/// 所有「进度百分比」都走这里，避免进度条与「N / M」各写一份公式。
pub fn percent_of(done: usize, total: usize) -> u32 {
    if total == 0 {
        return 0;
    }
    ((done.min(total) as f64 / total as f64) * 100.0).round() as u32
}

impl Dict {
    pub fn advance_practice_generation(&mut self) {
        self.tui_practice_generation =
            Some(self.tui_practice_generation.unwrap_or(0).wrapping_add(1));
    }

    pub fn system(id: &str, name: &str, description: &str) -> Self {
        Self {
            id: id.to_string(),
            en_name: id.to_string(),
            name: name.to_string(),
            description: description.to_string(),
            language: "en".to_string(),
            system: true,
            per_day_study_number: crate::domain::constants::DEFAULT_PER_DAY,
            ..Default::default()
        }
    }

    /// 词典的身份标识集合（id / enName 都可能被当作路由参数使用）。
    pub fn identity_list(&self) -> Vec<String> {
        let mut list = Vec::new();
        for value in [&self.id, &self.en_name] {
            if !value.is_empty() && !list.contains(value) {
                list.push(value.clone());
            }
        }
        list
    }

    pub fn matches_id(&self, id: &str) -> bool {
        !id.is_empty() && self.identity_list().iter().any(|value| value == id)
    }

    /// 有效词数（以 words 为准，兼容 length 字段缺省的数据）。
    ///
    /// 这是全站**唯一**的「词数 / 进度分母」口径：进度百分比、「N / M 词」、
    /// 词库页、结算与 `tw task` 都从这里取。任何地方再拿 `length` 当分母，
    /// 都会在「元数据与实际词表不一致」时和别的显示对不上（见 [`DictProgress`]）。
    pub fn effective_length(&self) -> usize {
        if self.words.is_empty() {
            self.length
        } else {
            self.words.len()
        }
    }

    pub(crate) fn needs_progress_repair(&self) -> bool {
        let n = self.words.len();
        n > 0 && (self.last_learn_index > n || (self.last_learn_index == n && !self.complete))
    }

    /// 按词表实际词数校准 `length` 与学习进度；返回是否校正过进度。
    ///
    /// 词库目录里的 `length` 只是登记值，装载词表后以 `words` 为准重新校准
    /// （对齐上游 `words.vue` init 的 `length = dict.words.length`）。旧存档里
    /// 按登记值推进过的 `lastLearnIndex` 会越过真实词数：把它夹回末位并直接
    /// 标记完成（同一处上游是 `lastLearnIndex > length` 夹回 + `complete = true`），
    /// 否则这种存档既学不动（没有新词可取）也永远到不了总复习阶段。
    ///
    /// 返回 `true` 表示进度被校正过：此时的断点缓存属于校正前的进度，调用方
    /// 应丢弃它（上游这里调 `resetCacheData()`）。
    pub fn normalize_progress(&mut self) -> bool {
        if self.words.is_empty() {
            return false;
        }
        let length = self.words.len();
        self.length = length;
        if !self.needs_progress_repair() {
            return false;
        }
        self.last_learn_index = length;
        self.complete = true;
        true
    }

    /// 学习进度：百分比和「已学 N / M 词」都从这一份快照取。
    pub fn progress(&self) -> DictProgress {
        let total = self.effective_length();
        DictProgress {
            learned: self.last_learn_index.min(total),
            total,
            complete: self.complete,
        }
    }

    pub fn progress_percent(&self) -> u32 {
        self.progress().percent()
    }

    pub fn per_day(&self) -> usize {
        if self.complete {
            return self.per_day_study_number.max(1);
        }
        let length = self.effective_length().max(1);
        self.per_day_study_number.clamp(1, length)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct BookGroup {
    pub book_list: Vec<Dict>,
    pub study_index: i32,
}
// ── 设置 ───────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct FsrsParameters {
    pub request_retention: f64,
    pub maximum_interval: f64,
    pub w: Vec<f64>,
    pub enable_fuzz: bool,
    pub enable_short_term: bool,
    pub learning_steps: Vec<String>,
    pub relearning_steps: Vec<String>,
}

impl Default for FsrsParameters {
    fn default() -> Self {
        crate::domain::constants::default_fsrs_parameters()
    }
}

/// 设置状态。只建模 TUI 需要读写的字段，其余字段通过 `extra` 原样保留。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct SettingState {
    pub sound_type: String,
    pub word_review_ratio: i64,
    pub auto_add_random_review_when_no_due: bool,
    pub word_practice_mode: WordPracticeMode,
    pub word_practice_type: WordPracticeType,
    pub ignore_case: bool,
    pub input_wrong_clear: bool,
    pub auto_next_word: bool,
    pub repeat_count: i64,
    pub repeat_custom_count: Option<i64>,
    pub wait_time_for_change_word: i64,
    pub space_cooldown_time: i64,
    pub ignore_simple_word: bool,
    pub show_word_question: bool,
    pub show_etymology_and_rel_words: bool,
    pub show_near_word: bool,
    pub show_usage_tips: bool,
    pub always_show_note: bool,
    pub theme: String,
    pub dictation: bool,
    pub translate: bool,
    pub ignore_symbol: bool,
    pub fsrs_easy_limit: i64,
    pub fsrs_good_limit: i64,
    pub fsrs_hard_limit: i64,
    pub fsrs_parameters: FsrsParameters,
    /// 快捷键表：动作名 → 键位（上游 `shortcutKeyMap`，同样式 `Record<string,string>`）
    pub shortcut_key_map: BTreeMap<String, String>,
    // ── 音频（上游同名字段，终端里由系统 TTS / 响铃实现）──────────────
    /// 是否朗读单词
    pub word_sound: bool,
    /// 单词发音音量（百分比）
    pub word_sound_volume: i64,
    /// 单词发音倍速
    pub word_sound_speed: f64,
    /// 是否播放键音
    pub keyboard_sound: bool,
    /// 键音音量（百分比）
    pub keyboard_sound_volume: i64,
    /// 键音包名称（上游可选机械键盘 / 笔记本键盘等；终端统一用响铃）
    pub keyboard_sound_file: String,
    /// 是否播放对错提示音
    pub effect_sound: bool,
    /// 提示音音量（百分比）
    pub effect_sound_volume: i64,
    /// 是否朗读文章句子
    pub article_sound: bool,
    /// 文章朗读音量（百分比）
    pub article_sound_volume: i64,
    /// 文章朗读倍速
    pub article_sound_speed: f64,
    /// 例句朗读音量（百分比）
    pub sentence_sound_volume: i64,
    /// 例句朗读倍速
    pub sentence_sound_speed: f64,
    /// 发音来源：`system`（系统 TTS）或 `youdao`（有道接口）
    pub tts_source: String,
    /// TUI 专属：练习页是否使用 2 倍大字（空间足够时）
    #[serde(rename = "tuiBigWord")]
    pub tui_big_word: bool,
    #[serde(rename = "_ignoreWatch")]
    pub ignore_watch: bool,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for SettingState {
    fn default() -> Self {
        Self {
            sound_type: "us".to_string(),
            word_review_ratio: 3,
            auto_add_random_review_when_no_due: false,
            word_practice_mode: WordPracticeMode::System,
            word_practice_type: WordPracticeType::FollowWrite,
            ignore_case: true,
            input_wrong_clear: false,
            auto_next_word: false,
            repeat_count: 1,
            repeat_custom_count: None,
            wait_time_for_change_word: 300,
            space_cooldown_time: 0,
            ignore_simple_word: false,
            show_word_question: true,
            show_etymology_and_rel_words: false,
            show_near_word: true,
            show_usage_tips: true,
            always_show_note: true,
            theme: "auto".to_string(),
            dictation: false,
            translate: true,
            ignore_symbol: true,
            fsrs_easy_limit: 0,
            fsrs_good_limit: 3,
            fsrs_hard_limit: 6,
            fsrs_parameters: FsrsParameters::default(),
            shortcut_key_map: BTreeMap::new(),
            word_sound: true,
            word_sound_volume: 100,
            word_sound_speed: 1.0,
            keyboard_sound: true,
            keyboard_sound_volume: 100,
            keyboard_sound_file: "笔记本键盘".to_string(),
            effect_sound: true,
            effect_sound_volume: 100,
            article_sound: true,
            article_sound_volume: 100,
            article_sound_speed: 1.0,
            sentence_sound_volume: 100,
            sentence_sound_speed: 1.0,
            tts_source: "system".to_string(),
            tui_big_word: true,
            ignore_watch: false,
            extra: serde_json::Map::new(),
        }
    }
}

impl SettingState {
    /// 重复次数（100 表示使用自定义值，与 Web 一致）。
    pub fn effective_repeat_count(&self) -> i64 {
        let value = if self.repeat_count == 100 {
            self.repeat_custom_count.unwrap_or(0)
        } else {
            self.repeat_count
        };
        value.max(1)
    }

    pub fn wait_ms(&self) -> u64 {
        self.wait_time_for_change_word.clamp(0, 10_000) as u64
    }

    pub fn space_cooldown_ms(&self) -> u64 {
        self.space_cooldown_time.clamp(0, 10_000) as u64
    }

    /// 解析后的快捷键表（缺失或非法条目回退默认绑定）。
    pub fn shortcut_map(&self) -> crate::domain::shortcut::ShortcutMap {
        crate::domain::shortcut::ShortcutMap::from_stored(&self.shortcut_key_map)
    }

    /// 按「英式 / 美式」选择系统 TTS 的音色。
    ///
    /// Windows 上恒为 `Microsoft Zira Desktop`：Windows 没有保证存在的英式
    /// 系统音色，`soundType` 在这里只影响有道发音的 `type`。音色没装时
    /// PowerShell 脚本会退回已安装的英文音色，并把原因写进运行日志。
    /// macOS 用 `Samantha` / `Daniel`；Linux 的 espeak 用 `en`。
    pub fn tts_voice(&self, sound_type: &str) -> &'static str {
        if cfg!(target_os = "windows") {
            "Microsoft Zira Desktop"
        } else if cfg!(target_os = "macos") {
            if sound_type == "uk" {
                "Daniel"
            } else {
                "Samantha"
            }
        } else {
            "en"
        }
    }
}

// ── 练习状态 / 数据 ─────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct PracticeState {
    pub stage: WordPracticeStage,
    pub start_date: i64,
    pub spend: i64,
    pub total: usize,
    pub new_word_number: usize,
    pub review_word_number: usize,
    pub input_word_number: usize,
    pub wrong: usize,
    pub timer_paused: bool,
    pub timer_pause_reason: Option<String>,
    pub segments: Vec<[i64; 2]>,
}

impl Default for PracticeState {
    fn default() -> Self {
        Self {
            stage: WordPracticeStage::FollowWriteNewWord,
            start_date: 0,
            spend: 0,
            total: 0,
            new_word_number: 0,
            review_word_number: 0,
            input_word_number: 0,
            wrong: 0,
            timer_paused: false,
            timer_pause_reason: None,
            segments: Vec::new(),
        }
    }
}

impl PracticeState {
    pub fn reset_session(&mut self) {
        self.wrong = 0;
        self.input_word_number = 0;
        self.new_word_number = 0;
        self.review_word_number = 0;
        self.spend = 0;
        self.segments.clear();
        self.start_date = crate::domain::timer::now_ms();
        self.timer_paused = false;
        self.timer_pause_reason = None;
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Candidate {
    pub word: Word,
    pub similarity: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Question {
    pub candidates: Vec<Candidate>,
    pub correct_index: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct PracticeData {
    pub index: usize,
    pub words: Vec<Word>,
    pub wrong_words: Vec<Word>,
    pub exclude_words: Vec<String>,
    pub all_wrong_words: Vec<String>,
    pub is_typing_wrong_word: bool,
    /// word -> wrongTimes
    pub wrong_times_map: HashMap<String, i64>,
    pub wrong_times: i64,
    pub rating_map: HashMap<String, Rating>,
    pub question: Option<Question>,
}

impl PracticeData {
    pub fn current_word(&self) -> Option<&Word> {
        self.words.get(self.index)
    }

    pub fn current_word_or_default(&self) -> Word {
        self.words.get(self.index).cloned().unwrap_or_default()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct TaskWords {
    pub new: Vec<Word>,
    pub review: Vec<Word>,
}

impl TaskWords {
    pub fn total(&self) -> usize {
        self.new.len() + self.review.len()
    }

    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }
}

// ── 基础状态 ───────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct BaseState {
    pub simple_words: Vec<String>,
    pub load: bool,
    pub word: BookGroup,
    pub article: BookGroup,
    pub dict_list_version: u32,
    /// word -> FSRS 卡片
    pub fsrs_data: HashMap<String, Card>,
    /// word -> 个人笔记
    pub note_data: HashMap<String, String>,
    #[serde(rename = "_ignoreWatch")]
    pub ignore_watch: bool,
}

impl Default for BaseState {
    fn default() -> Self {
        Self {
            simple_words: SIMPLE_WORDS.iter().map(|word| word.to_string()).collect(),
            load: false,
            word: BookGroup {
                book_list: vec![
                    Dict::system(DICT_WORD_COLLECT, "收藏", ""),
                    Dict::system(DICT_WORD_WRONG, "错词", ""),
                    Dict::system(DICT_WORD_KNOWN, "已掌握", "已掌握后的单词不会出现在练习中"),
                ],
                study_index: -1,
            },
            article: BookGroup {
                book_list: vec![Dict::system(DICT_ARTICLE_COLLECT, "收藏", "")],
                study_index: -1,
            },
            dict_list_version: 1,
            fsrs_data: HashMap::new(),
            note_data: HashMap::new(),
            ignore_watch: false,
        }
    }
}

impl BaseState {
    fn find_system(&self, id: &str) -> Option<&Dict> {
        self.word
            .book_list
            .iter()
            .find(|dict| dict.system && dict.matches_id(id))
    }

    fn find_system_mut(&mut self, id: &str) -> Option<&mut Dict> {
        self.word
            .book_list
            .iter_mut()
            .find(|dict| dict.system && dict.matches_id(id))
    }

    /// 内置词典（收藏 / 错词 / 已掌握）在 word.book_list 里的下标。
    ///
    /// 按 id / enName 匹配，不假设它们固定占 0~2：Web 存档的 book_list
    /// 顺序不保证与本仓库默认值相同。
    pub fn system_dict_index(&self, id: &str) -> Option<usize> {
        self.word
            .book_list
            .iter()
            .position(|dict| dict.system && dict.matches_id(id))
    }

    pub fn collect_word(&self) -> Option<&Dict> {
        self.find_system(DICT_WORD_COLLECT)
    }

    pub fn wrong(&self) -> Option<&Dict> {
        self.find_system(DICT_WORD_WRONG)
    }

    pub fn known(&self) -> Option<&Dict> {
        self.find_system(DICT_WORD_KNOWN)
    }

    pub fn collect_word_mut(&mut self) -> Option<&mut Dict> {
        self.find_system_mut(DICT_WORD_COLLECT)
    }

    pub fn wrong_mut(&mut self) -> Option<&mut Dict> {
        self.find_system_mut(DICT_WORD_WRONG)
    }

    pub fn known_mut(&mut self) -> Option<&mut Dict> {
        self.find_system_mut(DICT_WORD_KNOWN)
    }

    pub fn known_words(&self) -> Vec<String> {
        self.known()
            .map(|dict| dict.words.iter().map(Word::lower).collect())
            .unwrap_or_default()
    }

    pub fn known_words_set(&self) -> std::collections::HashSet<String> {
        self.known()
            .map(|dict| dict.words.iter().map(Word::lower).collect())
            .unwrap_or_default()
    }

    pub fn all_ignore_words(&self) -> Vec<String> {
        let mut list = self.known_words();
        list.extend(self.simple_words.iter().map(|word| word.to_lowercase()));
        list
    }

    pub fn all_ignore_words_set(&self) -> std::collections::HashSet<String> {
        self.all_ignore_words().into_iter().collect()
    }

    /// 当前忽略集合：是否忽略简单词由设置决定（与 Web 的 getIgnoreWordsSet 一致）。
    pub fn ignore_words_set(&self, ignore_simple_word: bool) -> std::collections::HashSet<String> {
        if ignore_simple_word {
            self.all_ignore_words_set()
        } else {
            self.known_words_set()
        }
    }

    /// 当前学习词典。
    /// 可收藏的目标词典下标：收藏词典 + 用户自建词典（与上游 `getCollectibleDicts` 一致）。
    pub fn collectible_dict_indices(&self) -> Vec<usize> {
        self.word
            .book_list
            .iter()
            .enumerate()
            .filter(|(_, dict)| dict.id == DICT_WORD_COLLECT || dict.custom)
            .map(|(index, _)| index)
            .collect()
    }

    pub fn study_dict(&self) -> Option<&Dict> {
        if self.word.study_index < 0 {
            return None;
        }
        self.word.book_list.get(self.word.study_index as usize)
    }

    pub fn study_dict_mut(&mut self) -> Option<&mut Dict> {
        if self.word.study_index < 0 {
            return None;
        }
        self.word.book_list.get_mut(self.word.study_index as usize)
    }

    /// 设置当前学习词典：已存在则就地更新元数据，否则追加。
    /// Current study dictionary index within `word.book_list`.
    pub fn study_dict_index(&self) -> Option<usize> {
        if self.word.study_index < 0 {
            return None;
        }
        let index = self.word.study_index as usize;
        if index < self.word.book_list.len() {
            Some(index)
        } else {
            None
        }
    }

    /// Point the study dictionary at book_list entry `index`.
    pub fn set_study_index(&mut self, index: usize) {
        if index < self.word.book_list.len() {
            self.word.study_index = index as i32;
        }
    }

    pub fn set_study_dict(&mut self, dict: Dict) {
        if let Some(index) = self.word.book_list.iter().position(|item| {
            item.matches_id(&dict.id)
                || (!dict.en_name.is_empty() && item.matches_id(&dict.en_name))
        }) {
            let existing = &mut self.word.book_list[index];
            let words = if dict.words.is_empty() {
                std::mem::take(&mut existing.words)
            } else {
                dict.words
            };
            let last_learn_index = dict.last_learn_index;
            let per_day = dict.per_day_study_number;
            let complete = dict.complete;
            existing.words = words;
            // `length` 只服务「词表还没加载」的兜底（存档 shake 后只剩元数据）：
            // 词表在手里就以它为准，否则存档里会留下比实际词表大的假分母。
            existing.length = if existing.words.is_empty() {
                // 词表加载不到时只剩元数据：优先目录里声明的词数，目录也没写才
                // 沿用存档里的旧值（不用 max——那会把存档里已校正的长度重新抬高）。
                if dict.length > 0 {
                    dict.length
                } else {
                    existing.length
                }
            } else {
                existing.words.len()
            };
            existing.last_learn_index = last_learn_index;
            existing.per_day_study_number = per_day;
            existing.complete = complete;
            existing.name = dict.name;
            existing.en_name = dict.en_name;
            // `custom` 标记要跟着更新：词典从内置切成自建（或反过来）时，
            // 落盘前的 `shake_common_dict` 会按这个标记决定要不要清词表。
            existing.custom = dict.custom;
            self.word.study_index = index as i32;
        } else {
            let mut dict = dict;
            // 同上：词表在手里时 `length` 就是实际词数，不再另存一份可能过期的计数。
            if !dict.words.is_empty() {
                dict.length = dict.words.len();
            }
            self.word.book_list.push(dict);
            self.word.study_index = (self.word.book_list.len() - 1) as i32;
        }
    }

    /// 清理非系统词典的词表（存档只保留元数据，词表按需从资源加载）。
    pub fn shake_common_dict(&mut self) {
        for dict in &mut self.word.book_list {
            if !dict.custom && !dict.system {
                dict.words.clear();
            }
        }
        for dict in &mut self.article.book_list {
            if !dict.system {
                dict.articles.clear();
            }
        }
    }

    pub fn study_progress(&self) -> u32 {
        self.study_dict()
            .map(|dict| dict.progress_percent())
            .unwrap_or(0)
    }

    pub fn collect_count(&self) -> usize {
        self.collect_word()
            .map(|dict| dict.words.len())
            .unwrap_or(0)
    }

    pub fn wrong_count(&self) -> usize {
        self.wrong().map(|dict| dict.words.len()).unwrap_or(0)
    }

    pub fn known_count(&self) -> usize {
        self.known().map(|dict| dict.words.len()).unwrap_or(0)
    }
}

// ── 练习缓存（与 Web 的 PracticeSaveWord compact v2 对应）─────────────────────

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct TaskWordsStr {
    pub new: Vec<String>,
    pub review: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct PracticeDataCompact {
    pub index: usize,
    pub exclude_words: Vec<String>,
    pub all_wrong_words: Vec<String>,
    pub is_typing_wrong_word: bool,
    pub wrong_times_map: HashMap<String, i64>,
    pub wrong_times: i64,
    pub rating_map: HashMap<String, Rating>,
    pub words_str: Vec<String>,
    pub wrong_words_str: Vec<String>,
    pub question: Option<serde_json::Value>,
}

/// 会话快照（用于断点续练）。
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct PracticeSessionSnapshot {
    pub flow_id: String,
    pub cursor: PracticeFlowCursor,
    pub node_working_word_keys: Option<Vec<String>>,
}

/// 内存态的练习缓存（词表为完整的 Word，落盘时转字符串）。
#[derive(Clone, Debug, Default)]
pub struct PracticeCache {
    pub task_words: TaskWords,
    pub practice_data: PracticeData,
    pub stat_store_data: PracticeState,
    pub session_snapshot: PracticeSessionSnapshot,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct PracticeCacheCompact {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tui_dict_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tui_practice_generation: Option<u64>,
    pub task_words_str: TaskWordsStr,
    pub practice_data: Option<PracticeDataCompact>,
    pub stat_store_data: Option<PracticeState>,
    pub session_snapshot: Option<PracticeSessionSnapshot>,
}

impl PracticeCacheCompact {
    /// 旧版没有归属信息，只在任务词都能在当前词典找到时接受。
    pub fn belongs_to(&self, dict: &Dict) -> bool {
        if self.tui_practice_generation != dict.tui_practice_generation {
            return false;
        }
        if let Some(id) = &self.tui_dict_id {
            return dict.matches_id(id);
        }
        let words: std::collections::HashSet<_> = dict.words.iter().map(|w| &w.word).collect();
        self.task_words_str
            .new
            .iter()
            .chain(&self.task_words_str.review)
            .all(|word| words.contains(word))
    }

    /// 结构上是否具备可恢复的内容（不检查当前词典能否匹配到这些词）。
    ///
    /// `PracticeCacheCompact` 整体带 `#[serde(default)]`，因此 `{"val":{}}`
    /// 也能反序列化成 `Some(默认值)`；只看 `Option::is_some()` 会把这种
    /// 空壳当成「上次任务」，主页显示断点、按 Enter 却静默新建。
    pub fn has_restorable_content(&self) -> bool {
        (!self.task_words_str.new.is_empty() || !self.task_words_str.review.is_empty())
            && self.practice_data.is_some()
            && self.stat_store_data.is_some()
            && self.session_snapshot.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict_with_words(count: usize, length: usize, last_learn_index: usize) -> Dict {
        Dict {
            length,
            last_learn_index,
            words: (0..count)
                .map(|index| Word::new(format!("w{index}")))
                .collect(),
            ..Dict::default()
        }
    }

    /// 进度百分比按词表实际词数算：登记值偏大时不能把真实进度压下去
    /// （4/5 学完应显示 80%，而不是按登记 8 词算成 50%）。
    #[test]
    fn progress_percent_uses_the_actual_word_count() {
        let mut sample = dict_with_words(5, 8, 4);
        assert_eq!(sample.progress_percent(), 80);
        sample.last_learn_index = 5;
        assert_eq!(sample.progress_percent(), 100);
    }

    /// 装载校正：登记值偏大时把 length 校准成实际词数，越过末尾的进度夹回并
    /// 直接标记完成（否则旧存档既学不动也到不了总复习阶段）。
    #[test]
    fn normalize_progress_clamps_to_the_actual_word_count_and_marks_complete() {
        let mut sample = dict_with_words(5, 8, 8);
        assert!(sample.normalize_progress(), "应报告校正过进度");
        assert_eq!(sample.length, 5, "length 应校准成实际词数");
        assert_eq!(sample.last_learn_index, 5, "进度应夹回实际词数");
        assert!(sample.complete, "到词表末尾应标记完成");
    }

    /// 健康词典（进度没越过实际词数）不被改动，也不丢断点。
    #[test]
    fn normalize_progress_keeps_a_healthy_dict_untouched() {
        let mut sample = dict_with_words(5, 8, 3);
        assert!(!sample.normalize_progress());
        assert_eq!(sample.length, 5);
        assert_eq!(sample.last_learn_index, 3);
        assert!(!sample.complete);
    }

    /// 进度已经到实际末尾但 `complete` 没置位（登记值偏大时就是这样卡住的）：
    /// 装载校正要把它补成完成态，否则主页进不了总复习阶段。
    #[test]
    fn normalize_progress_completes_a_dict_that_reached_the_end() {
        let mut sample = dict_with_words(5, 8, 5);
        assert!(sample.normalize_progress());
        assert_eq!(sample.length, 5);
        assert_eq!(sample.last_learn_index, 5);
        assert!(sample.complete);
    }

    /// 已经是完成态的词典不重复报告校正（避免每次启动都丢断点）。
    #[test]
    fn normalize_progress_is_idempotent_on_a_completed_dict() {
        let mut sample = dict_with_words(5, 5, 5);
        sample.complete = true;
        assert!(!sample.normalize_progress(), "已完成且长度一致时不需要校正");
        assert_eq!(sample.last_learn_index, 5);
        assert!(sample.complete);
    }

    /// 内置词典（词条为空、length 也可能是 0）不参与校正。
    #[test]
    fn normalize_progress_leaves_dicts_without_words_alone() {
        let mut empty = Dict::default();
        assert!(!empty.normalize_progress());
        assert_eq!(empty.length, 0);
    }

    /// 百分比与「N / M 词」共用有效词数这个分母：目录元数据比实际词表大时，
    /// 不能按元数据算百分比。
    #[test]
    fn progress_uses_the_effective_word_count_as_denominator() {
        let dict = dict_with_words(12, 20, 6);
        assert_eq!(dict.effective_length(), 12);
        assert_eq!(dict.progress_percent(), 50);
        assert_eq!(
            dict.progress(),
            DictProgress {
                learned: 6,
                total: 12,
                complete: false,
            }
        );
    }

    /// `last_learn_index` 超出有效词数时夹紧，进度不会超过 100%。
    #[test]
    fn progress_clamps_learned_to_the_effective_length() {
        let dict = dict_with_words(12, 20, 18);
        assert_eq!(dict.progress().learned, 12);
        assert_eq!(dict.progress_percent(), 100);
    }

    /// 词表为空（存档 shake 后）时回退到元数据里的词数。
    #[test]
    fn empty_word_list_falls_back_to_the_stored_length() {
        let dict = dict_with_words(0, 20, 5);
        assert_eq!(dict.effective_length(), 20);
        assert_eq!(dict.progress_percent(), 25);
    }

    /// `complete` 优先：学完后固定 100%。
    #[test]
    fn completed_dictionary_is_always_full() {
        let mut dict = dict_with_words(12, 20, 3);
        dict.complete = true;
        assert_eq!(dict.progress_percent(), 100);
    }

    /// 百分比只有一份公式：0 分母记 0，其余四舍五入。
    #[test]
    fn percent_of_rounds_and_handles_zero() {
        assert_eq!(percent_of(0, 0), 0);
        assert_eq!(percent_of(5, 0), 0);
        assert_eq!(percent_of(1, 3), 33);
        assert_eq!(percent_of(2, 3), 67);
        assert_eq!(percent_of(12, 12), 100);
        assert_eq!(percent_of(9, 6), 100, "分子大于分母时夹到 100");
    }

    /// 词表在手里时 `length` 校正为 `words.len()`；词表为空时保留元数据兜底。
    #[test]
    fn set_study_dict_keeps_length_in_sync_with_the_word_list() {
        let mut base = BaseState::default();
        let mut dict = dict_with_words(12, 20, 0);
        dict.id = "toy".to_string();
        base.set_study_dict(dict);
        let stored = base.study_dict().expect("应设为当前词典");
        assert_eq!(stored.length, 12, "词表在手里时 length 应校正");
        assert_eq!(stored.effective_length(), 12);

        // shake 之后词表为空，length 作为元数据保留（下次启动按 id 重新加载词表）。
        base.shake_common_dict();
        let stored = base.study_dict().expect("应仍为当前词典");
        assert!(stored.words.is_empty());
        assert_eq!(stored.effective_length(), 12);
    }
}
