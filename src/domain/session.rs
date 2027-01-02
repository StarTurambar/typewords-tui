//! 单词练习会话控制器（对应 Web 的 usePracticeWordSession）。

use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};

use crate::domain::flow::navigator::{NavState, Navigator, Notice};
use crate::domain::flow::{
    FlowStartResult, PracticeFlowConfig, PracticeFlowCursor, PracticePhase, flow_for_mode,
    resolve_flow_start, stage_for_cursor,
};
use crate::domain::question::build_question;
use crate::domain::rng::{Rng, shuffle};
use crate::domain::scheduler::Scheduler;
use crate::domain::statistics::flush_stat_to_store;
use crate::domain::timer::{self, close_open_segment};
use crate::domain::types::{
    BaseState, Dict, PracticeCache, PracticeCacheCompact, PracticeData, PracticeDataCompact,
    PracticeState, Question, RATING_GOOD, SettingState, TaskWords, TaskWordsStr, Word,
    WordPracticeMode, WordPracticeStage, WordPracticeType,
};
use crate::domain::typing::TypingSettings;

// ── 显隐策略 ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PracticeViewState {
    pub practice_type: WordPracticeType,
    pub is_word_masked: bool,
    pub is_show_translate: bool,
    pub reveal_all: bool,
}

pub fn resolve_view_defaults(practice_type: WordPracticeType) -> (bool, bool) {
    match practice_type {
        WordPracticeType::Spell => (true, true),
        WordPracticeType::Listen => (true, false),
        WordPracticeType::Dictation => (true, true),
        WordPracticeType::Identify => (false, false),
        _ => (false, true),
    }
}

#[derive(Clone, Debug)]
pub struct DisplayPolicy {
    pub practice_type: WordPracticeType,
    pub phase_key: String,
    pub word_mask_override: Option<bool>,
    pub translate_override: Option<bool>,
    pub show_full_word: bool,
    pub show_word_result: bool,
    pub reveal_words: HashSet<String>,
}

impl Default for DisplayPolicy {
    fn default() -> Self {
        Self {
            practice_type: WordPracticeType::FollowWrite,
            phase_key: String::new(),
            word_mask_override: None,
            translate_override: None,
            show_full_word: false,
            show_word_result: false,
            reveal_words: HashSet::new(),
        }
    }
}

// ── 会话 ───────────────────────────────────────────────────────────────────

pub struct PracticeSession {
    pub nav: Navigator,
    pub data: PracticeData,
    pub task_words: TaskWords,
    pub all_words: Vec<Word>,
    pub display: DisplayPolicy,
    pub mode: WordPracticeMode,
    pub complete: bool,
    pub last_word_key: String,
    /// 本轮结算前的学习进度起点，供「重学本组」把进度恢复到本轮开始处。
    /// 忽略词会稀释按新词数倒推，只有记下真实起点才不会在重学后跳过新词。
    pub round_start_index: Option<usize>,
    /// 上一次推进是否要求重置当前单词的键入状态（对应 Web 的 `EventKey.resetWord`）。
    ///
    /// 进入组内巩固 / 错词巩固时若组头仍是同一个单词，单词键不变，界面不会自行重置，
    /// 必须由推进器显式置位。由界面层在 `after_advance` 读取并清除。
    pub reset_word: bool,
}

fn shuffle_words(rng: &mut Rng, words: &mut [Word]) {
    shuffle(rng, words);
}

impl PracticeSession {
    pub fn new(mode: WordPracticeMode) -> Self {
        Self::with_flow(mode, flow_for_mode(mode))
    }

    /// 用指定的流程定义创建会话（自定义流程走这里）。
    pub fn with_flow(
        mode: WordPracticeMode,
        flow: crate::domain::flow::PracticeFlowConfig,
    ) -> Self {
        Self {
            nav: Navigator::new(flow),
            data: PracticeData::default(),
            task_words: TaskWords::default(),
            all_words: Vec::new(),
            display: DisplayPolicy::default(),
            mode,
            complete: false,
            last_word_key: String::new(),
            round_start_index: None,
            reset_word: false,
        }
    }

    pub fn flow(&self) -> &PracticeFlowConfig {
        &self.nav.flow
    }

    pub fn cursor(&self) -> &PracticeFlowCursor {
        &self.nav.cursor
    }

    pub fn current_word(&self) -> Word {
        self.data
            .current_word()
            .cloned()
            .unwrap_or_else(Word::default)
    }

    pub fn has_words(&self) -> bool {
        !self.data.words.is_empty()
    }

    pub fn phase(&self) -> PracticePhase {
        self.nav.current_phase()
    }

    /// 当前阶段（上游 `WordPracticeStage`，写入存档的 `statStoreData.stage`）。
    pub fn stage(&self) -> WordPracticeStage {
        stage_for_cursor(&self.nav.flow, &self.nav.cursor)
    }

    pub fn practice_type(&self) -> WordPracticeType {
        self.phase().practice_type
    }

    pub fn phase_key(&self) -> String {
        let cursor = &self.nav.cursor;
        let loop_key = cursor
            .loop_range
            .as_ref()
            .map(|range| range.sub_step_index.to_string())
            .unwrap_or_else(|| "main".to_string());
        let action_key = if cursor.in_wrong_word_clear {
            cursor.end_action_index.unwrap_or(0).to_string()
        } else {
            "main".to_string()
        };
        format!(
            "{}@{}:{}:{}:{}:{}",
            self.nav.flow.id,
            self.nav.flow.version,
            cursor.node_index,
            cursor.step_index,
            action_key,
            loop_key
        )
    }

    pub fn view_state(&self) -> PracticeViewState {
        let (default_mask, default_translate) = resolve_view_defaults(self.practice_type());
        let is_word_masked = self.display.word_mask_override.unwrap_or(default_mask);
        let is_show_translate = self.display.translate_override.unwrap_or(default_translate);
        let reveal_all = self.display.show_full_word || self.display.show_word_result;
        PracticeViewState {
            practice_type: self.practice_type(),
            is_word_masked: if reveal_all { false } else { is_word_masked },
            is_show_translate: if reveal_all { true } else { is_show_translate },
            reveal_all,
        }
    }

    pub fn set_word_masked(&mut self, value: bool) {
        let (default_mask, _) = resolve_view_defaults(self.practice_type());
        self.display.word_mask_override = if value == default_mask {
            None
        } else {
            Some(value)
        };
    }

    pub fn toggle_dictation(&mut self) {
        let current = self.view_state().is_word_masked;
        self.set_word_masked(!current);
    }

    pub fn toggle_translate(&mut self) {
        let (_, default_translate) = resolve_view_defaults(self.practice_type());
        let next = !self.view_state().is_show_translate;
        self.display.translate_override = if next == default_translate {
            None
        } else {
            Some(next)
        };
    }

    /// 阶段或单词切换后同步显隐与键入状态；返回 (word_changed, phase_changed)。
    pub fn refresh(&mut self) -> (bool, bool) {
        let word_key = self.current_word().word;
        let word_changed = word_key != self.last_word_key;
        let phase_key = self.phase_key();
        let phase_changed = phase_key != self.display.phase_key;

        self.display.practice_type = self.practice_type();
        if phase_changed {
            self.display.phase_key = phase_key;
            self.display.word_mask_override = None;
            self.display.translate_override = None;
            self.display.show_full_word = false;
            self.display.show_word_result = false;
            self.display.reveal_words.clear();
        }
        if word_changed {
            self.display.show_full_word = false;
            self.display.show_word_result = false;
            self.last_word_key = word_key;
        }
        (word_changed, phase_changed)
    }

    /// 显示完整单词（遮罩状态下会记一次错误）。
    pub fn show_word(&mut self, base: &mut BaseState, stat: &mut PracticeState) {
        let word = self.current_word();
        if word.word.is_empty() {
            return;
        }
        let practice_type = self.practice_type();
        let masked = self.view_state().is_word_masked;
        if (practice_type != WordPracticeType::FollowWrite || masked)
            && !self.display.show_word_result
            && !self.display.reveal_words.contains(&word.word)
        {
            self.display.reveal_words.insert(word.word.clone());
            self.on_type_wrong(base, stat);
        }
        self.display.show_full_word = true;
    }

    pub fn hide_word(&mut self) {
        self.display.show_full_word = false;
    }

    pub fn update_question(&mut self, rng: &mut Rng) {
        let word = self.current_word();
        if self.practice_type() == WordPracticeType::Identify && !word.word.is_empty() {
            self.data.question = build_question(&word, &self.all_words, rng, 4);
        } else {
            self.data.question = None;
        }
    }

    /// 新词出现时应该朗读哪个词；`None` 表示不朗读。
    ///
    /// 对齐上游 `WordTypingCore.reset` + `TypeWord.playWord`（NewWord /
    /// ResetSameWord 触发）：换词时朗读当前单词，**默写阶段除外**——默写的
    /// 单词是遮罩的，朗读等于直接念出答案（上游 `reset` 也只在
    /// `practiceType !== Dictation` 时播放）。
    ///
    /// 是否真的出声由 `word_sound`（单词自动发音）决定，由调用方判断。
    pub fn auto_pronounce_word(&self) -> Option<&str> {
        if self.practice_type() == WordPracticeType::Dictation {
            return None;
        }
        let word = self.data.current_word()?;
        if word.word.is_empty() {
            None
        } else {
            Some(word.word.as_str())
        }
    }

    pub fn typing_settings(settings: &SettingState) -> TypingSettings {
        TypingSettings {
            ignore_case: settings.ignore_case,
            repeat_count: settings.effective_repeat_count(),
            wait_ms: settings.wait_ms(),
            space_cooldown_ms: settings.space_cooldown_ms(),
            auto_next_word: settings.auto_next_word,
            input_wrong_clear: settings.input_wrong_clear,
        }
    }

    // ── 会话初始化 ───────────────────────────────────────────────────────

    pub fn initialize_task(
        &mut self,
        task: TaskWords,
        rng: &mut Rng,
        stat: &mut PracticeState,
        now: i64,
    ) -> FlowStartResult {
        // 保留会话自带的流程（可能是用户自建流程），只重置游标
        self.nav.reset();
        self.complete = false;
        self.reset_word = false;
        self.round_start_index = None;
        let mut task_words = task;
        let start = resolve_flow_start(&self.nav.flow, &task_words, &[], &mut |words| {
            shuffle_words(rng, words)
        })
        .unwrap_or_else(|| FlowStartResult {
            words: Vec::new(),
            total: 0,
            new_word_number: 0,
            review_word_number: 0,
            cursor: crate::domain::flow::get_initial_cursor(),
        });
        task_words.new.retain(Word::is_usable);
        task_words.review.retain(Word::is_usable);
        self.task_words = task_words;
        self.nav.set_cursor(start.cursor.clone());
        self.nav.initialize_node_words(start.words.clone());

        self.data = PracticeData {
            words: start.words.clone(),
            ..PracticeData::default()
        };

        stat.reset_session();
        stat.total = start.total;
        stat.new_word_number = start.new_word_number;
        stat.review_word_number = start.review_word_number;
        stat.start_date = now;
        timer::resume(stat, now);

        self.update_question(rng);
        self.last_word_key = String::new();
        self.refresh();
        start
    }

    pub fn apply_cache(
        &mut self,
        cache: &PracticeCache,
        rng: &mut Rng,
        stat: &mut PracticeState,
        now: i64,
    ) -> bool {
        let previous = (
            self.task_words.clone(),
            self.data.clone(),
            stat.clone(),
            self.nav.build_snapshot(),
        );

        self.task_words = cache.task_words.clone();
        self.data = cache.practice_data.clone();
        *stat = cache.stat_store_data.clone();
        self.mode = self.nav.flow.mode;

        let restored =
            self.nav
                .restore_snapshot(&cache.session_snapshot, &self.task_words, &self.data);
        if !restored {
            self.task_words = previous.0;
            self.data = previous.1;
            *stat = previous.2;
            self.nav
                .restore_snapshot(&previous.3, &self.task_words, &self.data);
            return false;
        }

        self.mode = self.nav.flow.mode;
        if !stat.timer_paused {
            timer::resume(stat, now);
        }
        self.complete = false;
        self.reset_word = false;
        self.last_word_key = String::new();
        self.refresh();
        self.update_question(rng);
        true
    }

    pub fn build_cache(&self) -> PracticeCache {
        PracticeCache {
            task_words: self.task_words.clone(),
            practice_data: self.data.clone(),
            stat_store_data: PracticeState::default(),
            session_snapshot: self.nav.build_snapshot(),
        }
    }

    // ── 推进 ─────────────────────────────────────────────────────────────

    pub fn next(
        &mut self,
        base: &mut BaseState,
        stat: &mut PracticeState,
        rng: &mut Rng,
        is_typing: bool,
    ) -> Vec<Notice> {
        let known = base.known_words_set();
        let is_simple = move |word: &str| known.contains(&word.to_lowercase());
        let mut notices = Vec::new();
        let mut reset_word = false;
        let mut completed = false;
        {
            let mut state = NavState {
                data: &mut self.data,
                task_words: &self.task_words,
                stat,
                is_simple: &is_simple,
                rng,
                notices: &mut notices,
                reset_word: &mut reset_word,
                completed: &mut completed,
            };
            self.nav.next(&mut state, is_typing, false);
        }
        self.reset_word = reset_word;
        if completed {
            self.complete = true;
        }
        notices
    }

    pub fn prev(
        &mut self,
        base: &BaseState,
        stat: &mut PracticeState,
        rng: &mut Rng,
    ) -> Vec<Notice> {
        let known = base.known_words_set();
        let is_simple = move |word: &str| known.contains(&word.to_lowercase());
        let mut notices = Vec::new();
        let mut reset_word = false;
        let mut completed = false;
        let mut state = NavState {
            data: &mut self.data,
            task_words: &self.task_words,
            stat,
            is_simple: &is_simple,
            rng,
            notices: &mut notices,
            reset_word: &mut reset_word,
            completed: &mut completed,
        };
        self.nav.prev(&mut state);
        self.reset_word = reset_word;
        notices
    }

    pub fn skip_step(
        &mut self,
        base: &BaseState,
        stat: &mut PracticeState,
        rng: &mut Rng,
    ) -> Vec<Notice> {
        let known = base.known_words_set();
        let is_simple = move |word: &str| known.contains(&word.to_lowercase());
        let mut notices = Vec::new();
        let mut reset_word = false;
        let mut completed = false;
        let mut state = NavState {
            data: &mut self.data,
            task_words: &self.task_words,
            stat,
            is_simple: &is_simple,
            rng,
            notices: &mut notices,
            reset_word: &mut reset_word,
            completed: &mut completed,
        };
        self.nav.skip_step(&mut state);
        self.reset_word = reset_word;
        if completed {
            self.complete = true;
        }
        notices
    }

    // ── 单词操作 ─────────────────────────────────────────────────────────

    fn add_exclude_word(&mut self) {
        let key = self.current_word().word;
        if !key.is_empty() && !self.data.exclude_words.contains(&key) {
            self.data.exclude_words.push(key);
        }
    }

    pub fn on_type_wrong(&mut self, base: &mut BaseState, _stat: &mut PracticeState) {
        let word = self.current_word();
        if word.word.is_empty() {
            return;
        }
        self.data.wrong_times += 1;
        if !self.data.all_wrong_words.contains(&word.word) {
            self.data.all_wrong_words.push(word.word.clone());
        }

        if let Some(wrong_dict) = base.wrong_mut()
            && !wrong_dict.words.iter().any(|item| item.word == word.word)
        {
            wrong_dict.words.push(word.clone());
            wrong_dict.length = wrong_dict.words.len();
        }

        if !self
            .data
            .wrong_words
            .iter()
            .any(|item| item.word == word.word)
        {
            self.data.wrong_words.push(word.clone());
        }
        if let Some(index) = self
            .data
            .exclude_words
            .iter()
            .position(|key| key == &word.word)
        {
            self.data.exclude_words.remove(index);
        }
    }

    fn resolve_identify_correct(&mut self, base: &mut BaseState) {
        let word = self.current_word();
        if let Some(index) = self
            .data
            .wrong_words
            .iter()
            .position(|item| item.word == word.word)
        {
            self.data.wrong_words.remove(index);
        }
        self.data.all_wrong_words.retain(|key| key != &word.word);
        self.data.wrong_times = 0;
        self.add_exclude_word();

        if let Some(wrong_dict) = base.wrong_mut()
            && let Some(index) = wrong_dict
                .words
                .iter()
                .position(|item| item.word == word.word)
        {
            wrong_dict.words.remove(index);
            wrong_dict.length = wrong_dict.words.len();
        }
    }

    pub fn on_word_know(&mut self, base: &mut BaseState) {
        let word = self.current_word().word;
        self.data.rating_map.insert(word, RATING_GOOD);
        self.resolve_identify_correct(base);
    }

    pub fn toggle_word_simple_for_current(&mut self, base: &mut BaseState) {
        let word = self.current_word();
        if word.word.is_empty() {
            return;
        }
        let is_simple = base
            .known()
            .map(|dict| {
                dict.words
                    .iter()
                    .any(|item| item.word.to_lowercase() == word.word.to_lowercase())
            })
            .unwrap_or(false);

        if let Some(known_dict) = base.known_mut() {
            if is_simple {
                known_dict
                    .words
                    .retain(|item| item.word.to_lowercase() != word.word.to_lowercase());
            } else {
                known_dict.words.push(word.clone());
            }
            known_dict.length = known_dict.words.len();
        }

        if let Some(index) = self
            .data
            .exclude_words
            .iter()
            .position(|key| key == &word.word)
        {
            self.data.exclude_words.remove(index);
        } else if !is_simple {
            self.data.exclude_words.push(word.word);
        }
    }

    pub fn on_word_mastered(&mut self, base: &mut BaseState) {
        self.toggle_word_simple_for_current(base);
        self.resolve_identify_correct(base);
    }

    pub fn skip(
        &mut self,
        base: &mut BaseState,
        stat: &mut PracticeState,
        rng: &mut Rng,
    ) -> Vec<Notice> {
        self.add_exclude_word();
        self.next(base, stat, rng, false)
    }

    pub fn random_write(&mut self, rng: &mut Rng) {
        shuffle(rng, &mut self.data.words);
        self.data.index = 0;
        self.set_word_masked(true);
    }

    pub fn toggle_collect(&mut self, base: &mut BaseState) {
        let word = self.current_word();
        if word.word.is_empty() {
            return;
        }
        if let Some(collect) = base.collect_word_mut() {
            if let Some(index) = collect
                .words
                .iter()
                .position(|item| item.word.to_lowercase() == word.word.to_lowercase())
            {
                collect.words.remove(index);
            } else {
                collect.words.push(word);
            }
            collect.length = collect.words.len();
        }
    }

    /// 把当前词收藏到指定词典（再次触发则取消收藏）。
    ///
    /// `dict_index` 是 `BaseState::word.book_list` 的下标。
    pub fn toggle_collect_to(&mut self, base: &mut BaseState, dict_index: usize) {
        let word = self.current_word();
        if word.word.is_empty() {
            return;
        }
        let Some(dict) = base.word.book_list.get_mut(dict_index) else {
            return;
        };
        if let Some(position) = dict
            .words
            .iter()
            .position(|item| item.word.to_lowercase() == word.word.to_lowercase())
        {
            dict.words.remove(position);
        } else {
            dict.words.push(word);
        }
        dict.length = dict.words.len();
    }

    pub fn is_collect(&self, base: &BaseState) -> bool {
        let word = self.current_word();
        base.collect_word()
            .map(|dict| {
                dict.words
                    .iter()
                    .any(|item| item.word.to_lowercase() == word.word.to_lowercase())
            })
            .unwrap_or(false)
    }

    pub fn is_simple(&self, base: &BaseState) -> bool {
        let word = self.current_word();
        base.known()
            .map(|dict| {
                dict.words
                    .iter()
                    .any(|item| item.word.to_lowercase() == word.word.to_lowercase())
            })
            .unwrap_or(false)
    }

    // ── 结算 ─────────────────────────────────────────────────────────────

    /// 推进当前词典的学习进度（对应 Web 的 updateCompletedDictProgress）。
    ///
    /// `last_learn_index` 是词表里的扫描位置：任务生成从它开始向后扫描、跳过
    /// 忽略词取新词。因此推进也必须按扫描终点走。只按新词数累加会让落点
    /// 落后于扫描终点，下一轮把刚学过的词再次当新词（issue #61）。
    ///
    /// 正常结算走 `settle`：它按本轮任务实际取到的新词还原扫描终点，不依赖
    /// 当前忽略集合（见 [`Self::round_scan_end`]）。这个按数量推进的版本只用于
    /// 复核 / 兜底（`create_next_task` 复核完成度、任务词与当前词表对不上时）。
    ///
    /// 词数取词表实际词数（`Dict::effective_length`），不认词库目录里的登记值
    /// `dict.length`：删过词 / 换过更短的词库文件后，登记值会大于真实词数，
    /// 按它判完成会让 `complete` 永远不置位，进度也永远追不上登记值。
    /// 进度本身也夹在 `[0, 实际词数]` 内，旧存档里已越过末尾的值会被夹回。
    ///
    /// 学完判定只看「当前位置之后还有没有可学的新词」：剩余词要么没有、
    /// 要么全在忽略集合里才置 `complete`。不再从 0 统计全表忽略词——
    /// 已经学过的前缀里的忽略词会把 `last_learn_index + ignore_count` 凑够
    /// 总词数，让还有可学新词的词库提前置完成（issue #61）。
    ///
    /// 忽略集合必须与任务生成同源（`BaseState::ignore_words_set`：全小写，
    /// 且受「忽略简单词」开关影响），比较时也统一走 `Word::lower`。两边口径
    /// 不一致时，词库尾部只剩 `Christ` 这类首字母大写的忽略词会被任务生成
    /// 当作「没有新词可学」，这里却仍判有可学新词，`complete` 就永不置位。
    pub fn advance_dict_progress(
        base: &mut BaseState,
        settings: &SettingState,
        new_word_number: usize,
    ) {
        let ignore_set = base.ignore_words_set(settings.ignore_simple_word);
        let Some(dict) = base.study_dict() else {
            return;
        };
        let length = dict.effective_length();
        let mut index = dict.last_learn_index.min(length);
        let mut to_consume = new_word_number;
        for word in dict.words.iter().skip(index) {
            if to_consume == 0 {
                break;
            }
            if !ignore_set.contains(&word.lower()) {
                to_consume -= 1;
            }
            index += 1;
        }
        Self::set_progress_end(base, &ignore_set, index);
    }

    /// 把进度落到给定扫描终点，并按当前忽略集合复核是否已经学完。
    fn set_progress_end(base: &mut BaseState, ignore_set: &HashSet<String>, end: usize) {
        if let Some(dict) = base.study_dict_mut() {
            let length = dict.effective_length();
            let index = end.min(length);
            dict.last_learn_index = index;
            let has_learnable_new = dict
                .words
                .iter()
                .skip(index)
                .any(|word| !ignore_set.contains(&word.lower()));
            if !has_learnable_new {
                dict.complete = true;
                dict.last_learn_index = length;
            }
        }
    }

    /// 本轮任务实际取到的新词在词表里的扫描终点。
    ///
    /// 任务生成时的忽略集合决定取到哪些词；生成之后忽略集合可能变化
    /// （练习中把当前词标为已掌握、自测选「已掌握」、中途退出后改设置再续练）。
    /// 结算若按当前忽略集合重数，会多跨一个词、跳过本轮没出现过的新词。这里
    /// 以本轮 `task_words.new` 为准：从进度起点按词表顺序找到第
    /// `new_word_number` 个新词的位置；任务词对不上当前词表时返回 `None`，
    /// 由调用方退回按数量推进。
    fn round_scan_end(
        base: &BaseState,
        start: usize,
        new_words: &[Word],
        new_word_number: usize,
    ) -> Option<usize> {
        let dict = base.study_dict()?;
        let counted = new_word_number.min(new_words.len());
        let mut cursor = start.min(dict.words.len());
        if counted == 0 {
            return Some(cursor);
        }
        let mut next = 0usize;
        for word in dict.words.iter().skip(cursor) {
            if next == counted {
                break;
            }
            if word.word == new_words[next].word {
                next += 1;
            }
            cursor += 1;
        }
        (next == counted).then_some(cursor)
    }

    pub fn settle(
        &mut self,
        base: &mut BaseState,
        settings: &SettingState,
        stat: &mut PracticeState,
        now: i64,
    ) {
        stat.wrong = self.data.all_wrong_words.len();
        if self.mode != WordPracticeMode::Shuffle {
            let round_start_index = base
                .study_dict()
                .map(|dict| dict.last_learn_index.min(dict.effective_length()));
            if let Some(start) = round_start_index {
                let ignore_set = base.ignore_words_set(settings.ignore_simple_word);
                // 按本轮任务实际取到的新词还原扫描终点，不按当前忽略集合重数：
                // 练习中标记已掌握 / 续练前改设置会让两者口径不同（PR #71 审查）。
                match Self::round_scan_end(base, start, &self.task_words.new, stat.new_word_number)
                {
                    Some(end) => Self::set_progress_end(base, &ignore_set, end),
                    None => Self::advance_dict_progress(base, settings, stat.new_word_number),
                }
            }
            self.round_start_index = round_start_index;
        }
        close_open_segment(stat, now);
        let (segments, spend) = timer::normalize_practice_timer(&stat.segments, stat.spend, now);
        stat.segments = segments;
        stat.spend = spend;

        if let Some(dict) = base.study_dict_mut() {
            flush_stat_to_store(dict, stat);
        }

        let scheduler = Scheduler::new(settings);
        let entries: Vec<(String, i64)> = self
            .data
            .wrong_times_map
            .iter()
            .map(|(word, times)| (word.clone(), *times))
            .collect();
        for (word, wrong_times) in entries {
            let rating = self
                .data
                .rating_map
                .get(&word)
                .copied()
                .unwrap_or_else(|| scheduler.grade_by_wrong_times(Some(wrong_times)));
            let previous = base.fsrs_data.get(&word).cloned();
            let reviewed_at = DateTime::from_timestamp_millis(now).unwrap_or_else(Utc::now);
            let card = scheduler.next_card(previous.as_ref(), rating, reviewed_at);
            base.fsrs_data.insert(word, card);
        }
    }

    pub fn create_repeat_task(
        &mut self,
        base: &mut BaseState,
        settings: &SettingState,
        stat: &PracticeState,
    ) -> TaskWords {
        let mut task_words = self.task_words.clone();
        let ignore_set = base.ignore_words_set(settings.ignore_simple_word);
        if self.mode == WordPracticeMode::Shuffle {
            task_words
                .review
                .retain(|word| !ignore_set.contains(&word.lower()));
        } else {
            if let Some(dict) = base.study_dict_mut() {
                // 回到本轮开始处，而不是按新词数倒推：忽略词夹在中间时
                // `last_learn_index - new_word_number` 会落在本轮中间，重学结算
                // 再从那里推进就会跳过没出现过的词。
                let start = self
                    .round_start_index
                    .unwrap_or_else(|| dict.last_learn_index.saturating_sub(stat.new_word_number))
                    .min(dict.effective_length());
                dict.last_learn_index = start;
                // 只有恢复起点之后还有可学新词时才清除完成标记：已学完词库的
                // 复习轮（`new_word_number == 0`）重学不能把 `complete` 清掉。
                let has_learnable_new = dict
                    .words
                    .iter()
                    .skip(start)
                    .any(|word| !ignore_set.contains(&word.lower()));
                if has_learnable_new {
                    dict.complete = false;
                }
            }
            task_words
                .new
                .retain(|word| !ignore_set.contains(&word.lower()));
            task_words
                .review
                .retain(|word| !ignore_set.contains(&word.lower()));
        }
        task_words
    }

    pub fn create_next_task(
        &mut self,
        base: &mut BaseState,
        settings: &SettingState,
        rng: &mut Rng,
        was_complete: bool,
    ) -> TaskWords {
        if self.mode == WordPracticeMode::Shuffle {
            return crate::domain::study_task::create_shuffle_task(base, settings, None, rng);
        }
        // 进度在 `settle`（上一轮结算）里已经推进过，这里只复核完成度，
        // 不能再加一次 `stat.new_word_number`：`stat` 要到下一轮
        // `initialize_task` 才重置，二次推进会让进度一次跳两组——被跳过的
        // 词永远不出现，主页百分比却已经越过它们（旧实现实测第 1 组学完
        // 直接出第 3 组，词表一半没教过）。
        if !was_complete {
            Self::advance_dict_progress(base, settings, 0);
        }
        crate::domain::study_task::create_study_task(base, settings, rng).task_words
    }

    pub fn create_task_from_group(
        &mut self,
        base: &mut BaseState,
        settings: &SettingState,
        rng: &mut Rng,
        group: usize,
    ) -> TaskWords {
        let per_day = base
            .study_dict()
            .map(Dict::per_day)
            .unwrap_or(crate::domain::constants::DEFAULT_PER_DAY);
        if let Some(dict) = base.study_dict_mut() {
            dict.last_learn_index = group.saturating_sub(1) * per_day;
        }
        crate::domain::study_task::create_study_task(base, settings, rng).task_words
    }

    /// 当前会话使用的提示词（自测面板用）。
    pub fn question(&self) -> Option<&Question> {
        self.data.question.as_ref()
    }
}

// ── 缓存序列化（Words ↔ 字符串）────────────────────────────────────────────

pub fn cache_to_compact(cache: &PracticeCache) -> PracticeCacheCompact {
    let practice_data = PracticeDataCompact {
        index: cache.practice_data.index,
        exclude_words: cache.practice_data.exclude_words.clone(),
        all_wrong_words: cache.practice_data.all_wrong_words.clone(),
        is_typing_wrong_word: cache.practice_data.is_typing_wrong_word,
        wrong_times_map: cache.practice_data.wrong_times_map.clone(),
        wrong_times: cache.practice_data.wrong_times,
        rating_map: cache.practice_data.rating_map.clone(),
        words_str: cache
            .practice_data
            .words
            .iter()
            .map(|word| word.word.clone())
            .collect(),
        wrong_words_str: cache
            .practice_data
            .wrong_words
            .iter()
            .map(|word| word.word.clone())
            .collect(),
        question: None,
    };
    PracticeCacheCompact {
        task_words_str: TaskWordsStr {
            new: cache
                .task_words
                .new
                .iter()
                .map(|word| word.word.clone())
                .collect(),
            review: cache
                .task_words
                .review
                .iter()
                .map(|word| word.word.clone())
                .collect(),
        },
        practice_data: Some(practice_data),
        stat_store_data: Some(cache.stat_store_data.clone()),
        session_snapshot: Some(cache.session_snapshot.clone()),
        ..Default::default()
    }
}

pub fn cache_from_compact(compact: &PracticeCacheCompact, words: &[Word]) -> Option<PracticeCache> {
    // 结构上就不可恢复的缓存直接拒绝；与主页「上次任务」的判据同源。
    if !compact.has_restorable_content() {
        return None;
    }
    let word_map: HashMap<&str, &Word> = words
        .iter()
        .map(|word| (word.word.as_str(), word))
        .collect();
    let restore = |keys: &[String]| -> Vec<Word> {
        keys.iter()
            .filter_map(|key| word_map.get(key.as_str()).map(|word| (*word).clone()))
            .collect()
    };

    let task_words = TaskWords {
        new: restore(&compact.task_words_str.new),
        review: restore(&compact.task_words_str.review),
    };
    if task_words.is_empty() {
        return None;
    }

    let practice_data_compact = compact.practice_data.as_ref()?;
    let stat_store_data = compact.stat_store_data.clone()?;
    let session_snapshot = compact.session_snapshot.clone()?;

    let words = restore(&practice_data_compact.words_str);
    let index = if words.is_empty() {
        0
    } else {
        practice_data_compact.index.min(words.len() - 1)
    };
    let practice_data = PracticeData {
        index,
        words,
        wrong_words: restore(&practice_data_compact.wrong_words_str),
        exclude_words: practice_data_compact.exclude_words.clone(),
        all_wrong_words: practice_data_compact.all_wrong_words.clone(),
        is_typing_wrong_word: practice_data_compact.is_typing_wrong_word,
        wrong_times_map: practice_data_compact.wrong_times_map.clone(),
        wrong_times: practice_data_compact.wrong_times,
        rating_map: practice_data_compact.rating_map.clone(),
        question: None,
    };

    Some(PracticeCache {
        task_words,
        practice_data,
        stat_store_data,
        session_snapshot,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::flow::flow_for_mode;
    use crate::domain::rng::seeded;

    fn task() -> TaskWords {
        let word = |text: &str| Word {
            word: text.to_string(),
            ..Word::default()
        };
        TaskWords {
            new: vec![word("hello")],
            review: vec![word("world")],
        }
    }

    fn session(mode: WordPracticeMode) -> PracticeSession {
        let mut session = PracticeSession::with_flow(mode, flow_for_mode(mode));
        let mut rng = seeded(7);
        let mut stat = PracticeState::default();
        let _ = session.initialize_task(task(), &mut rng, &mut stat, 0);
        session
    }

    /// 新词出现时自动朗读（对齐上游 TypeWord.playWord 的 NewWord 触发）；
    /// 默写阶段不朗读，否则会直接把答案念出来。
    #[test]
    fn new_words_are_auto_pronounced_in_every_mode_except_dictation() {
        for mode in [
            WordPracticeMode::System,
            WordPracticeMode::Free,
            WordPracticeMode::Review,
            WordPracticeMode::IdentifyOnly,
            WordPracticeMode::ListenOnly,
        ] {
            assert!(
                session(mode).auto_pronounce_word().is_some(),
                "{mode:?} 的新词应自动朗读"
            );
        }
        assert_eq!(
            session(WordPracticeMode::System).auto_pronounce_word(),
            Some("hello"),
            "系统模式先学新词"
        );
        assert_eq!(
            session(WordPracticeMode::Review).auto_pronounce_word(),
            Some("world"),
            "复习模式先复习到期词"
        );
        // 随机复习整轮都是默写，也不朗读。
        for mode in [WordPracticeMode::Shuffle, WordPracticeMode::DictationOnly] {
            assert_eq!(
                session(mode).auto_pronounce_word(),
                None,
                "{mode:?} 是默写流程，不该朗读答案"
            );
        }
    }

    /// 构造一本「目录登记词数」与词表实际词数不一致的学习词典。
    fn base_with(length: usize, words: usize, last_learn_index: usize) -> BaseState {
        let mut base = BaseState::default();
        let words: Vec<Word> = (0..words)
            .map(|index| Word::new(format!("word{index:02}")))
            .collect();
        base.word.book_list.push(Dict {
            id: "toy".to_string(),
            en_name: "toy".to_string(),
            name: "测试词库".to_string(),
            words,
            length,
            last_learn_index,
            per_day_study_number: 20,
            ..Dict::default()
        });
        let index = base.word.book_list.len() - 1;
        base.set_study_index(index);
        base
    }

    /// 学完判定吃的是词表实际词数，不是词库目录的登记值：
    /// 登记 8 词、实际 5 词时，学完 5 个词就要标记完成。
    #[test]
    fn advance_dict_progress_completes_by_the_actual_word_count() {
        let mut base = base_with(8, 5, 0);
        PracticeSession::advance_dict_progress(&mut base, &SettingState::default(), 5);
        let dict = base.study_dict().expect("当前词典");
        assert!(dict.complete, "实际 5 个词全部学完应标记完成");
        assert_eq!(dict.last_learn_index, 5, "进度应停在真实词数");
    }

    /// 结算推进不会把进度推过真实词数（登记值偏大时也不该出现 8/5 这种进度）。
    #[test]
    fn advance_dict_progress_never_exceeds_the_actual_word_count() {
        let mut base = base_with(8, 5, 3);
        PracticeSession::advance_dict_progress(&mut base, &SettingState::default(), 10);
        let dict = base.study_dict().expect("当前词典");
        assert_eq!(dict.last_learn_index, 5, "进度不应超过真实词数");
        assert!(dict.complete);
    }

    /// 存档里已经被写成登记值的进度（last_learn_index = length）会被夹回实际词数并置完成。
    #[test]
    fn advance_dict_progress_repairs_progress_beyond_the_actual_word_count() {
        let mut base = base_with(8, 5, 8);
        PracticeSession::advance_dict_progress(&mut base, &SettingState::default(), 0);
        let dict = base.study_dict().expect("当前词典");
        assert_eq!(dict.last_learn_index, 5, "越过末尾的进度应夹回真实词数");
        assert!(dict.complete);
    }

    /// 「学完」判定按有效词数：存档里的 `length` 比实际词表大时，
    /// 旧实现会把 `last_learn_index` 推到 12 却永远不置 `complete`。
    #[test]
    fn advancing_to_the_last_word_completes_the_dictionary() {
        let mut base = BaseState::default();
        base.word.book_list.push(Dict {
            length: 20,
            last_learn_index: 0,
            words: (0..12)
                .map(|index| Word::new(format!("w{index}")))
                .collect(),
            ..Dict::default()
        });
        // 默认存档里已经有三本内置词典，当前词典是刚追加的那本。
        base.word.study_index = (base.word.book_list.len() - 1) as i32;
        PracticeSession::advance_dict_progress(&mut base, &SettingState::default(), 12);
        let dict = base.study_dict().expect("应选中词典");
        assert!(dict.complete, "词表里的词全学完了应标记完成");
        assert_eq!(dict.last_learn_index, 12, "进度夹在有效词数内");
    }

    /// 忽略集合按小写比较：尾部只剩「首字母大写的已掌握词」时也要判完成。
    ///
    /// 内置 CET-4 里确有 Christ / Christian / Candy / Polish 等大写词；任务生成
    /// 用全小写忽略集合跳过它们，结算推进若拿原大小写比较就数不到，complete 永不置位。
    #[test]
    fn advance_dict_progress_counts_capitalized_ignored_words() {
        let mut base = base_with(0, 12, 11);
        base.study_dict_mut().expect("当前词典").words[11].word = "Word11".to_string();
        base.known_mut()
            .expect("应存在「已掌握」词典")
            .words
            .push(Word::new("Word11"));
        PracticeSession::advance_dict_progress(&mut base, &SettingState::default(), 0);
        let dict = base.study_dict().expect("当前词典");
        assert!(dict.complete, "尾部大写已掌握词应计入忽略项并判完成");
        assert_eq!(dict.last_learn_index, 12, "完成时进度应停在真实词数");
    }

    /// 「忽略简单词」开关也要影响结算推进：尾部只剩大写简单词时同样要判完成。
    #[test]
    fn advance_dict_progress_counts_capitalized_simple_words_when_enabled() {
        let mut base = base_with(0, 12, 11);
        base.study_dict_mut().expect("当前词典").words[11].word = "Word11".to_string();
        base.simple_words.push("Word11".to_string());
        let settings = SettingState {
            ignore_simple_word: true,
            ..SettingState::default()
        };
        PracticeSession::advance_dict_progress(&mut base, &settings, 0);
        let dict = base.study_dict().expect("当前词典");
        assert!(dict.complete, "开启忽略简单词后尾部大写简单词应计入忽略项");
    }

    /// 忽略词夹在中间时，进度要按扫描终点推进：每 4 个词忽略 1 个，
    /// 从 0 取 10 个新词后应落在 13（跨过 3/7/11），第 2 轮落在 26，
    /// 而不是只加新词数停在 10 / 20。
    #[test]
    fn advance_dict_progress_lands_on_the_scan_end_across_ignored_words() {
        let mut base = base_with(0, 100, 0);
        for index in (3..100).step_by(4) {
            base.simple_words.push(format!("word{index:02}"));
        }
        let settings = SettingState {
            ignore_simple_word: true,
            ..SettingState::default()
        };
        PracticeSession::advance_dict_progress(&mut base, &settings, 10);
        let dict = base.study_dict().expect("当前词典");
        assert_eq!(
            dict.last_learn_index, 13,
            "10 个新词跨过 3 个忽略词应落在扫描终点 13"
        );
        assert!(!dict.complete, "后面还有大量可学新词，不能判完成");

        PracticeSession::advance_dict_progress(&mut base, &settings, 10);
        let dict = base.study_dict().expect("当前词典");
        assert_eq!(dict.last_learn_index, 26, "第二轮继续按扫描终点推进");
        assert!(!dict.complete, "还剩可学新词时不能置完成");
    }

    /// 位置后面还有可学新词时，复核完成度不能拿全表忽略词数把词库提前
    /// 判完成（issue #61 的 `check_all` 路径）。
    #[test]
    fn rechecking_completion_never_counts_ignored_words_before_the_cursor() {
        let mut base = base_with(0, 100, 80);
        for index in (3..100).step_by(4) {
            base.simple_words.push(format!("word{index:02}"));
        }
        let settings = SettingState {
            ignore_simple_word: true,
            ..SettingState::default()
        };
        PracticeSession::advance_dict_progress(&mut base, &settings, 0);
        let dict = base.study_dict().expect("当前词典");
        assert!(!dict.complete, "80 之后还有可学新词，不能置完成");
        assert_eq!(dict.last_learn_index, 80, "复核不应推进进度");

        // 只有当前位置之后全是忽略词才判完成：99 处只剩被忽略的 word99。
        base.study_dict_mut().expect("当前词典").last_learn_index = 99;
        PracticeSession::advance_dict_progress(&mut base, &settings, 0);
        let dict = base.study_dict().expect("当前词典");
        assert!(dict.complete, "当前位置之后只剩忽略词应判完成");
        assert_eq!(dict.last_learn_index, 100);
    }

    /// 12 词里 3/7/11 被忽略、每次取 3 个新词：三轮各自跨过忽略词，
    /// 只有第三轮结束后（剩余位置全是忽略词）才置完成。
    #[test]
    fn progress_completes_only_after_the_last_learnable_word() {
        let mut base = base_with(0, 12, 0);
        for index in [3usize, 7, 11] {
            base.simple_words.push(format!("word{index:02}"));
        }
        let settings = SettingState {
            ignore_simple_word: true,
            ..SettingState::default()
        };
        PracticeSession::advance_dict_progress(&mut base, &settings, 3);
        assert_eq!(base.study_dict().unwrap().last_learn_index, 3);
        assert!(!base.study_dict().unwrap().complete);

        PracticeSession::advance_dict_progress(&mut base, &settings, 3);
        assert_eq!(base.study_dict().unwrap().last_learn_index, 7);
        assert!(!base.study_dict().unwrap().complete);

        PracticeSession::advance_dict_progress(&mut base, &settings, 3);
        let dict = base.study_dict().expect("当前词典");
        assert!(dict.complete, "最后一个可学词学完才应置完成");
        assert_eq!(dict.last_learn_index, 12, "完成时进度停在真实词数");
    }

    /// 「重学本组」要回到本轮开始处：忽略词使 `last_learn_index - new_word_number`
    /// 落在本轮中间，重学结算后再推进就会跳过没出现过的词。
    #[test]
    fn relearning_restores_the_round_start_index() {
        let mut base = base_with(0, 100, 0);
        for index in (3..100).step_by(4) {
            base.simple_words.push(format!("word{index:02}"));
        }
        base.study_dict_mut()
            .expect("当前词典")
            .per_day_study_number = 10;
        let settings = SettingState {
            ignore_simple_word: true,
            ..SettingState::default()
        };
        let mut session = PracticeSession::with_flow(
            WordPracticeMode::System,
            flow_for_mode(WordPracticeMode::System),
        );
        let mut rng = seeded(42);
        let result = crate::domain::study_task::create_study_task(&base, &settings, &mut rng);
        session.task_words = result.task_words;
        let new_word_number = session.task_words.new.len();
        let mut stat = PracticeState {
            new_word_number,
            ..PracticeState::default()
        };
        session.settle(&mut base, &settings, &mut stat, 0);
        assert_eq!(base.study_dict().expect("当前词典").last_learn_index, 13);

        let task = session.create_repeat_task(&mut base, &settings, &stat);
        assert!(!task.new.is_empty(), "重学应返回本轮的新词");
        let dict = base.study_dict().expect("当前词典");
        assert_eq!(dict.last_learn_index, 0, "重学应回到本轮开始前的进度");
        assert!(!dict.complete, "回到未学完的进度后不应保持完成标记");
    }

    /// 最后一组结算把词库置完成后，点「重学」恢复到组首（之后仍有可学新词）
    /// 必须把 complete 清掉，否则重学期间仍显示已学完。
    #[test]
    fn relearning_the_last_group_clears_complete_when_new_words_remain() {
        let mut base = base_with(0, 12, 7);
        for index in [3usize, 7, 11] {
            base.simple_words.push(format!("word{index:02}"));
        }
        let settings = SettingState {
            ignore_simple_word: true,
            ..SettingState::default()
        };
        let mut session = PracticeSession::with_flow(
            WordPracticeMode::System,
            flow_for_mode(WordPracticeMode::System),
        );
        session.task_words.new = vec![
            Word::new("word08"),
            Word::new("word09"),
            Word::new("word10"),
        ];
        let mut stat = PracticeState {
            new_word_number: 3,
            ..PracticeState::default()
        };
        session.settle(&mut base, &settings, &mut stat, 0);
        assert!(base.study_dict().expect("当前词典").complete);
        assert_eq!(base.study_dict().expect("当前词典").last_learn_index, 12);

        let task = session.create_repeat_task(&mut base, &settings, &stat);
        assert_eq!(task.new.len(), 3, "重学应返回本组的新词");
        let dict = base.study_dict().expect("当前词典");
        assert_eq!(dict.last_learn_index, 7, "重学应回到本组开始处");
        assert!(!dict.complete, "恢复起点后仍有可学新词，不能保持已完成标记");
    }

    /// 结算按本轮任务实际的新词还原扫描终点：任务生成后忽略集合变化
    /// （练习中把刚学的词标为已掌握）时，不能按新集合重数而多跨一个词、
    /// 跳过只有下一轮才会出现的新词（PR #71 审查）。
    #[test]
    fn settle_uses_the_round_task_words_when_the_ignore_set_changed() {
        let mut base = base_with(0, 12, 0);
        for index in [3usize, 7, 11] {
            base.simple_words.push(format!("word{index:02}"));
        }
        let settings = SettingState {
            ignore_simple_word: true,
            ..SettingState::default()
        };
        let mut session = PracticeSession::with_flow(
            WordPracticeMode::System,
            flow_for_mode(WordPracticeMode::System),
        );
        session.task_words.new = vec![
            Word::new("word00"),
            Word::new("word01"),
            Word::new("word02"),
        ];
        let mut stat = PracticeState {
            new_word_number: 3,
            ..PracticeState::default()
        };
        // 练习中把本轮第一个词标为已掌握：忽略集合变了，但本轮任务只有 0/1/2。
        base.known_mut()
            .expect("应存在「已掌握」词典")
            .words
            .push(Word::new("word00"));
        session.settle(&mut base, &settings, &mut stat, 0);
        let dict = base.study_dict().expect("当前词典");
        assert_eq!(
            dict.last_learn_index, 3,
            "结算应按本轮任务的扫描终点 3 推进，不能按新忽略集合数到 5"
        );
        assert!(!dict.complete, "后面还有可学新词，不能提前置完成");
    }

    /// 已学完词库的复习轮（`new_word_number == 0`）点「重学」不能把
    /// `complete` 清掉：恢复起点之后已经没有可学新词。
    #[test]
    fn relearning_a_review_only_round_keeps_a_completed_dictionary_complete() {
        let mut base = base_with(0, 12, 12);
        base.study_dict_mut().expect("当前词典").complete = true;
        let settings = SettingState::default();
        let mut session = PracticeSession::with_flow(
            WordPracticeMode::Review,
            flow_for_mode(WordPracticeMode::Review),
        );
        session.task_words.review = vec![Word::new("word00")];
        let mut stat = PracticeState::default();
        session.settle(&mut base, &settings, &mut stat, 0);
        assert_eq!(base.study_dict().unwrap().last_learn_index, 12);

        let task = session.create_repeat_task(&mut base, &settings, &stat);
        assert_eq!(task.review.len(), 1, "重学应返回本轮复习词");
        let dict = base.study_dict().expect("当前词典");
        assert_eq!(dict.last_learn_index, 12);
        assert!(
            dict.complete,
            "已学完词库的复习轮重学后应保持 complete，不能清成未完成"
        );
    }
}
