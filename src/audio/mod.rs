//! 音频：终端响铃、系统 TTS 与外部播放器。
//!
//! 上游是浏览器应用，用 `<audio>` 播放 mp3、用 `speechSynthesis` 朗读。终端没有
//! 统一的音频通道，这里用三种可降级的方式对齐：
//!
//! - **键音 / 对错音** → 终端响铃（BEL）。零延迟、零资源，代价是听不出差别。
//! - **发音 / 朗读** → 系统自带的 TTS：Windows 用一个**常驻**的 PowerShell 会话
//!   调 `System.Speech`（见 `tts` 的模块文档），macOS 用 `say`，Linux 用
//!   `espeak-ng` / `spd-say`。
//! - **有道发音**（可选）→ 下载 mp3 后交给外部播放器（`ffplay` / `mpv` / `vlc`），
//!   失败自动降级回系统 TTS。
//!
//! 所有播放都不阻塞界面：Windows 的朗读只往常驻会话的 stdin 写一行，其余播放
//! 与外部命令都是**即发即忘**的子进程，启动后不等待；Unix 上这些子进程由
//! [`reap`] 在下次播放前收割，避免退出后变成僵尸。
//!
//! 朗读有两个调用点：界面上显式的「播放发音」（练习页 `Ctrl+P`）与练习推进时的
//! **自动朗读**（新词出现时，对应上游的「单词自动发音」开关）。两者都受
//! `word_sound` 控制，语义与上游 `TypeWord.playWord` 一致。

pub mod bell;
pub mod player;
mod reap;
pub mod tts;

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::domain::types::SettingState;

/// 是否静音所有朗读（不含终端响铃）。
///
/// 只有测试会打开它：`App::build_for_test` 调 [`mute_speech`]，避免 `cargo test`
/// 真的启动系统 TTS 发声——练习页现在会在每次换词时自动朗读，不静音的话跑一遍
/// 测试就会念出几十个单词。正常运行时恒为 `false`。
static SPEECH_MUTED: AtomicBool = AtomicBool::new(false);

/// 静音朗读（仅供测试使用，正常运行时不要调用）。
#[doc(hidden)]
pub fn mute_speech() {
    SPEECH_MUTED.store(true, Ordering::Relaxed);
}

// 测试用的朗读记录。用 thread-local：`cargo test` 会并行跑多个用例，只有
// 打开记录的线程会写入，互不干扰。正常运行时 `RECORDING` 恒为 false。
thread_local! {
    static RECORDING: Cell<bool> = const { Cell::new(false) };
    static SPOKEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// 开始记录当前线程的朗读文本（仅供测试使用）。
#[doc(hidden)]
pub fn record_speech() {
    RECORDING.with(|recording| recording.set(true));
}

/// 取走当前线程已记录的朗读文本（仅供测试使用）。
#[doc(hidden)]
pub fn take_recorded_speech() -> Vec<String> {
    SPOKEN.with(|spoken| std::mem::take(&mut *spoken.borrow_mut()))
}

/// 朗读的唯一出口：测试记录 → 静音判断 → 系统 TTS。
fn deliver(text: &str, voice: &str, speed: f64) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    RECORDING.with(|recording| {
        if recording.get() {
            SPOKEN.with(|spoken| spoken.borrow_mut().push(text.to_string()));
        }
    });
    if SPEECH_MUTED.load(Ordering::Relaxed) {
        return;
    }
    tts::speak(text, voice, speed);
}

/// 播放键音（终端响铃）。
pub fn play_key(settings: &SettingState) {
    if settings.keyboard_sound {
        bell::ring();
    }
}

/// 播放「答对」提示音。
pub fn play_correct(settings: &SettingState) {
    if settings.effect_sound {
        bell::ring();
    }
}

/// 播放「答错」提示音。
pub fn play_wrong(settings: &SettingState) {
    if settings.effect_sound {
        bell::ring();
    }
}

/// 朗读一段文本（单词或句子）。
///
/// `speed` 是 0.5~3 的倍速，映射到各平台的语速参数。
pub fn speak(settings: &SettingState, text: &str, speed: f64) {
    speak_with(settings, text, speed, player::play_remote_pronunciation);
}

/// 朗读实现；`remote` 可注入，测试用它模拟「有道链路起不来」。
///
/// 有道只提供单词发音，且这条链路依赖外部程序与网络：任何一步走不通都必须
/// **回退到系统 TTS**，否则用户切到有道后得到的是彻底的静默。
fn speak_with<F>(settings: &SettingState, text: &str, speed: f64, remote: F)
where
    F: FnOnce(&str, &str) -> bool,
{
    if text.trim().is_empty() {
        return;
    }
    if settings.tts_source == "youdao" && remote(text, settings.sound_type.as_str()) {
        return;
    }
    deliver(text, settings.tts_voice(&settings.sound_type), speed);
}

/// 朗读单词发音（手动触发：练习页 `Ctrl+P`、单词测试页 `Ctrl+P`）。
///
/// 与自动朗读共用 `word_sound` 开关：关掉「单词发音」后既不自动读，也不响应
/// 手动键（与 [`crate::audio`] 文档里说明的语义一致）。
pub fn pronounce(settings: &SettingState, word: &str) {
    if !settings.word_sound {
        return;
    }
    speak(settings, word, settings.word_sound_speed);
}

/// 朗读文章句子。
pub fn speak_sentence(settings: &SettingState, sentence: &str) {
    if !settings.article_sound {
        return;
    }
    deliver(
        sentence,
        settings.tts_voice(&settings.sound_type),
        settings.article_sound_speed,
    );
}

/// 程序是否在 PATH 里且能执行（只查文件系统，不起进程）。
///
/// 系统 TTS 与有道播放共用这一处探测：能不能跑必须在启动子进程**之前**判定，
/// 否则「进程起来了但一行没跑」既不出声、也没有可降级的余地。
pub(crate) fn has_program(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let candidates: Vec<String> = if cfg!(target_os = "windows") {
        vec![
            program.to_string(),
            format!("{program}.exe"),
            format!("{program}.cmd"),
            format!("{program}.bat"),
        ]
    } else {
        vec![program.to_string()]
    };
    std::env::split_paths(&path)
        .any(|dir| candidates.iter().any(|name| is_runnable(&dir.join(name))))
}

/// PATH 项是否是可执行文件。
///
/// Unix 上只检查 `is_file()` 会把没有执行位的同名文件当成可用工具：脚本里的
/// `command -v` 判定失败，一行都没跑，调用方却以为已交给后台、不再降级。
fn is_runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Windows 子进程不创建可见的控制台窗口。
///
/// 不用 `-WindowStyle Hidden`：那正是安全软件「隐藏执行 PowerShell」规则最
/// 典型的匹配特征。系统 TTS 与有道播放共用这一处平台粘合，避免两份常量与
/// 调用各改各的。
#[cfg(windows)]
pub(crate) fn no_console_window(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x0800_0000);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn youdao_settings() -> SettingState {
        SettingState {
            tts_source: "youdao".to_string(),
            ..SettingState::default()
        }
    }

    /// 开始记录本线程的朗读文本，并清掉可能残留的记录。
    fn start_recording() {
        // 单元测试跑在 lib 测试二进制里，没人调用 `App::build_for_test`；
        // 不静音的话 `deliver` 会真的启动系统 TTS 念出 hello。
        mute_speech();
        let _ = take_recorded_speech();
        record_speech();
    }

    #[test]
    fn a_missing_program_is_reported_as_missing() {
        assert!(!has_program("definitely-not-a-real-program-xyz"));
    }

    #[test]
    fn a_broken_download_pipeline_falls_back_to_system_tts() {
        start_recording();
        let seen = std::cell::RefCell::new(None);
        // 有道链路起不来（缺 curl / 缺播放器 / 解释器起不来）时必须回退，
        // 否则用户切到有道后只会得到彻底的静默。
        speak_with(&youdao_settings(), "hello", 1.0, |word, sound_type| {
            *seen.borrow_mut() = Some((word.to_string(), sound_type.to_string()));
            false
        });
        assert_eq!(
            seen.borrow().as_ref(),
            Some(&("hello".to_string(), "us".to_string())),
            "有道链路应拿到单词与美式 / 英式音标类型"
        );
        assert_eq!(
            take_recorded_speech(),
            vec!["hello".to_string()],
            "下载链路失败必须降级回系统 TTS"
        );
    }

    #[test]
    fn a_working_download_pipeline_does_not_double_speak() {
        start_recording();
        speak_with(&youdao_settings(), "hello", 1.0, |_, _| true);
        assert!(
            take_recorded_speech().is_empty(),
            "有道链路已经接管时不能再叠一层系统 TTS"
        );
    }

    #[test]
    fn the_remote_pipeline_is_not_touched_with_the_system_source() {
        start_recording();
        let called = std::cell::Cell::new(false);
        speak_with(&SettingState::default(), "hello", 1.0, |_, _| {
            called.set(true);
            true
        });
        assert!(!called.get(), "系统 TTS 下不该碰有道链路");
        assert_eq!(take_recorded_speech(), vec!["hello".to_string()]);
    }
}
