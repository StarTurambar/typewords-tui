//! 收割即发即忘的子进程。
//!
//! 朗读与有道播放都只 `spawn`、从不等待：Rust 的 `Child` **没有** `Drop` 实现，
//! 句柄一丢，Unix 上子进程退出后就会一直是僵尸（`<defunct>`），直到父进程退出
//! 才被 init 收走——练习页每次换词都朗读，一场一百词的练习就能留下上百个。
//!
//! 做法不引入线程：每次登记新子进程之前，先对已登记项 `try_wait` 一遍，把退出
//! 的丢掉；还在跑的原样保留。Windows 没有僵尸概念（句柄关闭即回收），但两边走
//! 同一条路径，行为一致，测试也能在两个平台跑。

use std::process::Child;
use std::sync::{Mutex, MutexGuard, OnceLock};

/// 仍在运行的子进程。正常路径下长度≈并发播放数。
static CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());

/// 登记长度超过这个数时告警一次：多半是有播放器卡住不退出了。
const MAX_TRACKED: usize = 32;

/// 登记一个即发即忘的子进程，并顺手收割已经退出的。
pub(crate) fn track(child: Child) {
    reap_finished();
    let mut guard = lock();
    guard.push(child);
    if guard.len() > MAX_TRACKED {
        warn_once(guard.len());
    }
}

/// 收割已退出的子进程：`Ok(None)` 表示还在跑，保留。
fn reap_finished() {
    let mut guard = lock();
    guard.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
}

fn lock() -> MutexGuard<'static, Vec<Child>> {
    CHILDREN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 只告警一次：播放器卡住时每个新词都会走到这里。
fn warn_once(tracked: usize) {
    static WARNED: OnceLock<()> = OnceLock::new();
    if WARNED.set(()).is_ok() {
        crate::logging::warn(format!(
            "音频：已有 {tracked} 个子进程迟迟没有退出，可能有播放器卡住了；后续朗读 / 播放仍会继续"
        ));
    }
}

#[cfg(test)]
fn tracked() -> usize {
    lock().len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    /// 一个立刻退出的子进程。
    fn instant_exit() -> Child {
        let mut command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/c", "exit 0"]);
            command
        } else {
            Command::new("true")
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command.spawn().expect("应能启动立即退出的子进程")
    }

    /// 连续朗读 / 播放之后，退出的子进程必须被回收，不能只增不减。
    ///
    /// 这里等的是**真实子进程退出**（由操作系统调度），没有可注入的 `now`，
    /// 所以用有界的短轮询；正常机器上前几轮就收敛，最坏 1 秒。
    #[test]
    fn exited_children_are_reaped_instead_of_accumulating() {
        for _ in 0..8 {
            track(instant_exit());
        }
        let mut settled = false;
        for _ in 0..200 {
            reap_finished();
            if tracked() == 0 {
                settled = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            settled,
            "已退出的子进程应被收割，实际仍登记 {} 个",
            tracked()
        );
    }
}
