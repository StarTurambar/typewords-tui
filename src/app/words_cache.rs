//! 词条页过滤结果的缓存。
//!
//! 一帧里 [`App::filtered_word_indices`](crate::app::App::filtered_word_indices)
//! 会被调用 6 次：词条页自身的 `layout` / `render_header` / `render_list`、
//! 焦点高亮的 `page_selection_rect`（它又调一次 `words::layout` 与一次
//! `len`）、底栏提示的 `page_label`。每次都是 O(词数) 的全量扫描，而
//! 事件循环每 100 ms 必重绘一次（`event::poll` 超时后回到循环顶），
//! 所以即使不动键盘也在持续付这份钱：CET-4（2607 词）带搜索词时整帧
//! 10.9 ms、2 万词 31.9 ms，空闲也就 10 fps。
//!
//! 这里把过滤结果按帧缓存：键（词典 + 词数 + 搜索词 + 词表版本）不变就
//! 复用上一次的下标表，一帧最多算一次，空闲帧一次都不算。
//!
//! 缓存是**纯派生数据**：不进存档、不影响任何界面语义，删掉它只是回到
//! 「每帧重算 6 次」。键里的 `rev` 由 `App::touch_words` 推进（私有方法，
//! 见 `app::mod`）——凡是改写当前词典词表（内容 / 顺序 / 词数）的路径都
//! 必须调用它，否则「词数不变、内容变了」的改动（排序、改词条）会让界面
//! 停在旧结果上。

use std::rc::Rc;

/// 一次过滤结果：命中的原始下标，加上「凭什么算出来的」。
#[derive(Default)]
pub struct WordsFilterCache {
    key: Option<Key>,
    indices: Rc<[usize]>,
    /// 真正重算的次数。回归测试用它断言「一帧最多算一次」。
    computations: u64,
}

/// 缓存键：这四样任一变化都可能改变过滤结果。
#[derive(PartialEq, Eq)]
struct Key {
    /// 当前词典的 id（切词典要重算）。
    dict: Option<String>,
    /// 词数（增删词条要重算）。
    words: usize,
    /// 搜索词。
    filter: String,
    /// 词表版本号（排序 / 改词条这类「词数不变、内容变了」的改动靠它兜底）。
    rev: u64,
}

impl Key {
    fn matches(&self, dict: Option<&str>, words: usize, filter: &str, rev: u64) -> bool {
        self.rev == rev
            && self.words == words
            && self.filter == filter
            && self.dict.as_deref() == dict
    }
}

impl WordsFilterCache {
    /// 缓存是否还对得上给定的状态。
    pub fn is_valid(&self, dict: Option<&str>, words: usize, filter: &str, rev: u64) -> bool {
        self.key
            .as_ref()
            .is_some_and(|key| key.matches(dict, words, filter, rev))
    }

    /// 上一次算出来的命中下标。
    ///
    /// 返回 `Rc` 而不是 `&[usize]`：调用方遍布渲染 / 焦点 / 命中检测，
    /// 借一个 `Ref` 出去会让他们在 `&mut App` 面前动弹不得；克隆 `Rc`
    /// 只是一次引用计数自增，也不复制下标表。
    pub fn indices(&self) -> Rc<[usize]> {
        Rc::clone(&self.indices)
    }

    /// 重算次数（只增不减，测试用来数「这一帧算了几次」）。
    pub fn computations(&self) -> u64 {
        self.computations
    }

    /// 记下一次新的计算结果。
    pub fn store(
        &mut self,
        dict: Option<&str>,
        words: usize,
        filter: &str,
        rev: u64,
        indices: Vec<usize>,
    ) {
        self.key = Some(Key {
            dict: dict.map(str::to_string),
            words,
            filter: filter.to_string(),
            rev,
        });
        self.indices = Rc::from(indices);
        self.computations += 1;
    }
}
