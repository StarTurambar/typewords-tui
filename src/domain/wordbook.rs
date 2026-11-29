//! 词条管理：搜索过滤、自定义词典、批量标记。
//!
//! 对齐上游 `app/pages/(words)/dict.vue`、`components/word/WordMarkPickList.vue`
//! 与 `components/word/WordCollectPopover.vue` 的行为。

use crate::domain::types::{BaseState, Dict, Word};

/// 批量标记的种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkKind {
    /// 认识：记一次 Good 评级，本轮不再出现
    Know,
    /// 已掌握：加入「已掌握」词典，本轮不再出现
    Mastered,
    /// 不认识：加入「错词」词典
    Unknown,
}

/// 按搜索词过滤词条，返回命中的下标。
///
/// 搜索不区分大小写；空搜索返回全部。匹配单词本身或任意一条释义。
pub fn filter_words(words: &[Word], filter: &str) -> Vec<usize> {
    let needle = filter.trim().to_lowercase();
    if needle.is_empty() {
        return (0..words.len()).collect();
    }
    words
        .iter()
        .enumerate()
        .filter(|(_, word)| {
            contains_fold(&word.word, &needle)
                || word
                    .trans
                    .iter()
                    .any(|item| contains_fold(&item.cn, &needle))
        })
        .map(|(index, _)| index)
        .collect()
}

/// 大小写不敏感的子串匹配；`needle` 必须已经是**小写**的搜索词。
///
/// 等价于 `haystack.to_lowercase().contains(needle)`，但绝大多数词条不需要
/// 为一次比较复制一份字符串：`to_lowercase` 对每个词、每条释义各分配一次
/// `String`，CET-4（2607 词 × 2 条释义）过滤一次就是约 7450 次分配。
/// 两条免分配快路径：
///
/// 1. 待查文本是纯 ASCII：按字节忽略大小写比较（非 ASCII 的搜索词不可能
///    出现在 ASCII 文本里，直接判否）。
/// 2. 搜索词是 ASCII、待查文本里没有大写字母：`to_lowercase` 不改变任何
///    能匹配到该搜索词的字符，直接 `contains`。中文释义走的就是这条——
///    它们一个 ASCII 大写字母都没有。
///
/// 少数字符的小写映射会变出 ASCII（开尔文符号 `K` → `k`、`İ` → `i`），但
/// 它们本身都是大写字母，会被第 2 条的守卫挡在慢路径上；标题体字母
/// （`ǅ` 等）小写后仍是非 ASCII，匹配不到 ASCII 搜索词。
fn contains_fold(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        // 与 `contains("")` 同义；也让下面 `windows(0)` 的 panic 不可达。
        return true;
    }
    if haystack.is_ascii() {
        if !needle.is_ascii() {
            return false;
        }
        let hay = haystack.as_bytes();
        let pattern = needle.as_bytes();
        return pattern.len() <= hay.len()
            && hay
                .windows(pattern.len())
                .any(|window| window.eq_ignore_ascii_case(pattern));
    }
    if needle.is_ascii() && !haystack.chars().any(char::is_uppercase) {
        return haystack.contains(needle);
    }
    haystack.to_lowercase().contains(needle)
}

/// 新建一本自定义词典，返回它在 `word.book_list` 里的下标。
///
/// 自定义词典的词条存在存档里（`custom: true`），保存时不会被清空。
pub fn create_custom_dict(base: &mut BaseState, name: &str, words: Vec<Word>) -> usize {
    let name = name.trim();
    let name = if name.is_empty() {
        "我的词库".to_string()
    } else {
        name.to_string()
    };
    let id = format!("custom-{}", base.word.book_list.len());
    let length = words.len();
    let dict = Dict {
        id: id.clone(),
        en_name: id,
        name: name.clone(),
        description: "自建词库".to_string(),
        url: String::new(),
        length,
        words,
        custom: true,
        complete: false,
        ..Dict::default()
    };
    base.word.book_list.push(dict);
    base.word.book_list.len() - 1
}

/// 把一本词典复制成自定义词典，返回新词典的下标。
pub fn copy_dict(base: &mut BaseState, index: usize) -> Option<usize> {
    let source = base.word.book_list.get(index)?;
    let words = source.words.clone();
    let name = format!("{} 副本", source.name);
    Some(create_custom_dict(base, &name, words))
}

/// 把一批词条加入「已掌握」词典。
pub fn mark_mastered(base: &mut BaseState, words: &[Word]) {
    let Some(known) = base.known_mut() else {
        return;
    };
    for word in words {
        if !known
            .words
            .iter()
            .any(|item| item.word.eq_ignore_ascii_case(&word.word))
        {
            known.words.push(word.clone());
        }
    }
    known.length = known.words.len();
}

/// 把一批词条标记为「认识」。
///
/// 对齐上游 `onWordKnow` / 批量标记的 `know` 分支：记一次 Good 评级，
/// 并把词从「错词」词典里去掉——用户已经认识它，就不该继续留在错词本里。
pub fn mark_know(base: &mut BaseState, words: &[Word]) {
    let Some(wrong) = base.wrong_mut() else {
        return;
    };
    for word in words {
        if let Some(index) = wrong
            .words
            .iter()
            .position(|item| item.word.eq_ignore_ascii_case(&word.word))
        {
            wrong.words.remove(index);
        }
    }
    wrong.length = wrong.words.len();
}

/// 把一批词条加入「错词」词典。
pub fn mark_unknown(base: &mut BaseState, words: &[Word]) {
    let Some(wrong) = base.wrong_mut() else {
        return;
    };
    for word in words {
        if !wrong
            .words
            .iter()
            .any(|item| item.word.eq_ignore_ascii_case(&word.word))
        {
            wrong.words.push(word.clone());
        }
    }
    wrong.length = wrong.words.len();
}

/// 排序词条。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortOrder {
    /// 保持原样
    Normal,
    /// 按字母升序
    Ascending,
    /// 按字母降序
    Descending,
    /// 打乱
    Shuffle,
}

/// 按指定顺序重排词条。
///
/// 排序键必须用 `slice::sort_by_cached_key` 而不是 `slice::sort_by_key`：
/// 后者的闭包在每次比较时都会被调用，`to_lowercase()` 于是变成 O(n log n) 次
/// 分配——2607 词正序实测 200,011 次分配 / 7.65 MB，2 万词 1,638,489 次分配 /
/// 62 MB。缓存键版本每个词只折叠一次小写。两者都是稳定排序，大小写折叠口径
/// 完全一致（`Apple` 与 `apple` 仍是相等的键，相对顺序不变）。
pub fn sort_words(words: &mut [Word], order: SortOrder, rng: &mut crate::domain::rng::Rng) {
    match order {
        SortOrder::Normal => {}
        SortOrder::Ascending => {
            words.sort_by_cached_key(|word| word.word.to_lowercase());
        }
        SortOrder::Descending => {
            words.sort_by_cached_key(|word| std::cmp::Reverse(word.word.to_lowercase()));
        }
        SortOrder::Shuffle => crate::domain::rng::shuffle(rng, words),
    }
}

/// 排序方式的下一个。
impl SortOrder {
    pub fn next(self) -> Self {
        match self {
            SortOrder::Normal => SortOrder::Ascending,
            SortOrder::Ascending => SortOrder::Descending,
            SortOrder::Descending => SortOrder::Shuffle,
            SortOrder::Shuffle => SortOrder::Normal,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SortOrder::Normal => "原序",
            SortOrder::Ascending => "正序",
            SortOrder::Descending => "倒序",
            SortOrder::Shuffle => "随机",
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::types::Trans;

    fn word(text: &str, cn: &str) -> Word {
        Word {
            word: text.to_string(),
            trans: vec![Trans {
                pos: "n.".to_string(),
                cn: cn.to_string(),
                frequency: None,
            }],
            ..Word::default()
        }
    }

    /// 搜索不区分大小写，且单词与释义都参与匹配；空搜索返回全部。
    #[test]
    fn filter_words_matches_word_and_translations_ignoring_case() {
        let words = vec![word("Apple", "苹果"), word("banana", "香蕉")];
        assert_eq!(filter_words(&words, "APP"), vec![0], "单词应忽略大小写命中");
        assert_eq!(filter_words(&words, "香蕉"), vec![1], "释义应命中");
        assert_eq!(filter_words(&words, "  "), vec![0, 1], "空搜索返回全部");
        assert!(filter_words(&words, "zzz").is_empty());
    }

    /// ASCII 快路径不能改变语义：大写、混合大小写的搜索词同样命中。
    #[test]
    fn filter_words_ascii_fast_path_is_case_insensitive() {
        let words = vec![word("Hello", "你好"), word("WORLD", "世界")];
        assert_eq!(filter_words(&words, "ell"), vec![0]);
        assert_eq!(
            filter_words(&words, "world"),
            vec![1],
            "全大写词应被小写搜索词命中"
        );
        assert_eq!(filter_words(&words, "OrL"), vec![1]);
        assert!(
            filter_words(&words, "hello world").is_empty(),
            "搜索词不能跨词"
        );
    }

    /// 免分配快路径必须与 `to_lowercase().contains` 完全等价。
    ///
    /// 开尔文符号 `K`（U+212A）与 `İ`（U+0130）的小写映射会变出 ASCII 字母，
    /// 是「待查文本里没有大写字母」这条捷径唯一的反例来源——它们本身是大写，
    /// 必须落到慢路径上，结果与旧实现逐字节一致（`İ` 小写成 `i` + 组合点，
    /// 所以搜 `istanbul` 本来就不该命中）。
    #[test]
    fn filter_words_keeps_unicode_case_folding() {
        let cases = [
            ("\u{212A}elvin", "kelvin"),
            ("\u{212A}elvin", "Kelvin"),
            ("\u{130}stanbul", "i\u{307}"),
            ("\u{130}stanbul", "istanbul"),
            ("\u{130}stanbul", "Istanbul"),
            ("\u{c4}pfel", "\u{e4}pfel"),
            ("apple", "\u{c4}PFEL"),
            // 标题体字母：`is_uppercase()` 为假、小写后仍是非 ASCII。少了
            // `needle.is_ascii()` 守卫时这一例会走「直接 contains」而漏掉命中。
            ("\u{1c5}x", "\u{1c6}"),
            ("\u{4e2d}\u{6587}\u{91ca}\u{4e49}", "\u{91ca}\u{4e49}"),
        ];
        for (haystack, needle) in cases {
            // 旧实现：两边都 `to_lowercase` 之后 `contains`。
            let expected = haystack.to_lowercase().contains(&needle.to_lowercase());
            let words = vec![word(haystack, "")];
            assert_eq!(
                !filter_words(&words, needle).is_empty(),
                expected,
                "{haystack:?} 里搜 {needle:?} 应与 to_lowercase().contains 一致"
            );
        }
    }

    /// 非 ASCII 搜索词经释义命中；ASCII 快路径对非 ASCII 搜索词直接判否。
    #[test]
    fn filter_words_matches_non_ascii_needle_through_translations() {
        let words = vec![word("apple", "苹果"), word("pear", "梨")];
        assert_eq!(filter_words(&words, "苹果"), vec![0], "中文释义应命中");
        assert!(filter_words(&words, "香蕉").is_empty());
    }

    /// 排序仍按小写折叠比较，且相等键保持原序（稳定排序）。
    ///
    /// 这条守住 `sort_by_cached_key` 与旧 `sort_by_key` 的等价性：缓存键版本
    /// 每个词只折叠一次小写。若键口径变了（例如改成按原串比较），`Apple` 与
    /// `apple` 的相对顺序就会从「保持原序」变成按字节比较。
    #[test]
    fn sort_words_folds_case_and_keeps_equal_keys_stable() {
        let mut rng = crate::domain::rng::seeded(42);
        let mut words = vec![
            word("banana", ""),
            word("Apple", ""),
            word("apple", ""),
            word("Cherry", ""),
        ];
        sort_words(&mut words, SortOrder::Ascending, &mut rng);
        let order: Vec<&str> = words.iter().map(|item| item.word.as_str()).collect();
        assert_eq!(order, ["Apple", "apple", "banana", "Cherry"]);

        sort_words(&mut words, SortOrder::Descending, &mut rng);
        let order: Vec<&str> = words.iter().map(|item| item.word.as_str()).collect();
        assert_eq!(
            order,
            ["Cherry", "banana", "Apple", "apple"],
            "同键词（大小写不同）保持原序"
        );
    }
}
