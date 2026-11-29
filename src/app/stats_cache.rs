//! 按日聚合（主页 / 统计页）的缓存。
//!
//! `DailyAggregate::build` 要把全部 `statistics` 记录遍历一遍做本地时区换算 +
//! BTreeMap 插入：单次实测 0.456 ms（1500 条）/ 2.06 ms（5000 条）。而主页一帧
//! 要问 2 次（累计 + 本周）、统计页一帧要问 3 次（有记录的日子 + 累计 + 最近 14 天）
//! 外加每本词典 1 次，2.06 ms 的版本下统计页整帧 8.5 ms——已吃掉一半帧预算，
//! 且事件循环每 100 ms 必重绘一次，空闲时也在持续付这份钱。
//!
//! 这里按 [`DailyAggregate::fingerprint`] 缓存：键（词典数量 + 每本 id 与统计条数）
//! 不变就复用上一次的聚合，一帧最多算一次、空闲帧一次都不算。
//!
//! 缓存是**纯派生数据**：不进存档、不影响任何界面语义，删掉它只是回到「每帧重算」。

use std::rc::Rc;

use crate::domain::statistics::DailyAggregate;

/// 一次按日聚合的结果，加上「凭什么算出来的」。
#[derive(Default)]
pub struct StatsCache {
    key: Option<u64>,
    aggregate: Rc<DailyAggregate>,
    /// 真正重算的次数。回归测试用它断言「一帧最多算一次」。
    computations: u64,
}

impl StatsCache {
    /// 缓存是否还对得上给定的指纹。
    pub fn is_valid(&self, key: u64) -> bool {
        self.key == Some(key)
    }

    /// 上一次算出来的聚合。
    ///
    /// 返回 `Rc` 而不是借用：调用方遍布渲染路径（只有 `&App`），借一个 `Ref`
    /// 出去会让他们在 `&mut App` 面前动弹不得；克隆 `Rc` 只是一次引用计数自增。
    pub fn aggregate(&self) -> Rc<DailyAggregate> {
        Rc::clone(&self.aggregate)
    }

    /// 重算次数（只增不减，测试用来数「这一帧算了几次」）。
    pub fn computations(&self) -> u64 {
        self.computations
    }

    /// 记下一次新的计算结果。
    pub fn store(&mut self, key: u64, aggregate: DailyAggregate) {
        self.key = Some(key);
        self.aggregate = Rc::new(aggregate);
        self.computations += 1;
    }
}
