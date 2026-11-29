//! 系统 TTS：用系统自带的语音合成朗读文本。
//!
//! - Windows：所有朗读共用一个**常驻** PowerShell 会话，通过 stdin 逐行投喂
//!   `rate|text`，由 `System.Speech` 发声。整个运行期最多只起一个子进程：
//!   早期实现每句都新起一个 `powershell -WindowStyle Hidden`，既慢（每句加载
//!   一次 .NET），又会被安全软件的「隐藏执行 PowerShell」规则每句拦一次，
//!   多进程同时朗读还会抢麦。
//! - macOS：`say`。
//! - Linux：`espeak-ng`，缺了回退 `spd-say`（选择逻辑见 `select_program`，
//!   探测见 `availability`）。这两个平台仍是一次朗读一个即发即忘的子进程。
//!
//! 所有路径都不阻塞界面：Windows 只往管道写一行，其余平台 `spawn` 后不等待。
//! 非 Windows 平台在朗读前先做一次 PATH 预检，缺什么就放弃本次运行的朗读，
//! 不让用户只听到「没声音」。

use std::sync::OnceLock;

#[cfg(not(windows))]
use std::process::{Child, Command, Stdio};

#[cfg(not(windows))]
use std::sync::atomic::{AtomicBool, Ordering};

/// 朗读一段文本。
///
/// `voice` 为空时用系统默认音色；`speed` 是 0.5~3 的倍速。
pub fn speak(text: &str, voice: &str, speed: f64) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    #[cfg(windows)]
    {
        // 「PATH 里根本没有 powershell」可以在起会话之前判定；安全软件拦截
        // 只能在运行期发现，那条路径由 `session::speak_with` 记日志。
        if availability().is_err() {
            return;
        }
        report_voice_status();
        session::speak(text, voice, rate(speed));
    }

    #[cfg(not(windows))]
    speak_once(text, voice, speed);
}

/// 0.5~3 的倍速 → `System.Speech` 的 -10~10 语速。
#[cfg(any(windows, test))]
fn rate(speed: f64) -> i32 {
    ((speed.clamp(0.5, 3.0) - 1.0) * 10.0)
        .round()
        .clamp(-10.0, 10.0) as i32
}

/// 投喂给常驻会话的一行：`rate|text`。
///
/// 换行一律压成空格——协议按行切分，一句话不能被拆成两条命令；只按**第一个**
/// `|` 切分，所以文本里的 `|` 与引号都不需要转义。旧实现把整句拼进
/// PowerShell 脚本再做单引号转义，既怕引号也怕换行。
#[cfg(any(windows, test))]
fn protocol_line(rate: i32, text: &str) -> String {
    let text = text.replace(['\r', '\n'], " ");
    format!("{rate}|{text}")
}

/// 常驻会话脚本：读 stdin、逐行朗读，stdin EOF 时结束。
///
/// 脚本保持纯 ASCII（命令行按本地代码页传递）；文本与音色都不拼进脚本文本：
/// 文本走 stdin，音色走环境变量 `TYPEWORDS_TTS_VOICE`。
///
/// 音色**不能**追加在 `-Command` 之后的 argv 上：Windows PowerShell 会把
/// `-Command` 之后的所有参数拼进脚本文本而不是放进 `$args`，那样
/// `$args[0]` 永远是空的、`SelectVoice` 形同虚设，脚本跑完还会去执行
/// 那串音色名（`CommandNotFoundException`）。
#[cfg(any(windows, test))]
const SCRIPT: &str = "\
$ErrorActionPreference='Stop';
Add-Type -AssemblyName System.Speech;
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer;
$s.SetOutputToDefaultAudioDevice();
$voice = $env:TYPEWORDS_TTS_VOICE;
if ($voice) {
  try { $s.SelectVoice($voice) }
  catch {
    if ($env:TYPEWORDS_TTS_STATUS) { try { $voice | Out-File -FilePath $env:TYPEWORDS_TTS_STATUS -Encoding ascii -Append } catch { } }
    try {
      $alt = ($s.GetInstalledVoices() | Where-Object { $_.VoiceInfo.Culture.Name -like 'en-*' } | Select-Object -First 1).VoiceInfo.Name;
      if ($alt) { $s.SelectVoice($alt) }
    } catch { }
  }
}
$reader = [System.IO.StreamReader]::new([Console]::OpenStandardInput(), [System.Text.Encoding]::UTF8);
while ($null -ne ($line = $reader.ReadLine())) {
  $bar = $line.IndexOf('|');
  if ($bar -lt 1) { continue }
  $rate = 0;
  if (-not [int]::TryParse($line.Substring(0, $bar), [ref]$rate)) { continue }
  $text = $line.Substring($bar + 1);
  if (-not $text) { continue }
  $s.Rate = [Math]::Max(-10, [Math]::Min(10, $rate));
  try { $s.SpeakAsyncCancelAll(); [void]$s.SpeakAsync($text) } catch { }
}
";

/// 脚本回写「音色不可用」用的环境变量名（Windows）。
///
/// 脚本是异步处理的，Rust 侧没法同步等它；于是让它把失败原因写进一个临时
/// 文件，Rust 在下一次朗读前读走并记进日志（见 `report_voice_status`）。
#[cfg(any(windows, test))]
const ENV_STATUS: &str = "TYPEWORDS_TTS_STATUS";

#[cfg(windows)]
use std::path::PathBuf;

#[cfg(any(windows, test))]
use std::path::Path;

/// 状态文件路径：带上进程号，避免两个实例互相读到对方的告警。
#[cfg(windows)]
fn status_file() -> PathBuf {
    std::env::temp_dir().join(format!("typewords-tui-tts-{}.txt", std::process::id()))
}

/// 读走脚本留下的音色告警并写进运行日志。
///
/// 写 stdin 的那一刻脚本还没跑到 `SelectVoice`，所以只能在下一次朗读之前读；
/// 练习页连续换词，几秒内日志里就会出现这条记录。
#[cfg(windows)]
fn report_voice_status() {
    if let Some(voice) = take_voice_status(&status_file()) {
        crate::logging::warn(format!(
            "系统 TTS：音色 {voice} 不可用（多半没装该语音包），已退回系统默认英文音色"
        ));
    }
}

/// 读走状态文件：返回其中记下的音色名，并把文件删掉（避免重复告警）。
///
/// 空文件、读不到（文件不存在 / 权限）都返回 `None`。
#[cfg(any(windows, test))]
fn take_voice_status(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let _ = std::fs::remove_file(path);
    // 脚本用 ascii 写（不带 BOM），但别的工具可能留下 BOM，顺手剥掉。
    let voice = text.trim().trim_start_matches('\u{feff}').trim();
    (!voice.is_empty()).then(|| voice.to_string())
}

/// 非 Windows：一次朗读一个即发即忘的子进程。
#[cfg(not(windows))]
fn speak_once(text: &str, voice: &str, speed: f64) {
    let Ok(program) = availability() else {
        return;
    };
    speak_once_with(
        program,
        text,
        voice,
        speed,
        |mut command| command.spawn(),
        |message| crate::logging::warn(message),
    );
}

/// 朗读一次；`spawn` / `warn` 可注入，测试用它们模拟「程序起不来」。
///
/// `UNAVAILABLE` 是进程级的：起不来一次之后本次运行不再重试，避免每个新词
/// 都失败一次、往日志里重复刷同一条告警。
#[cfg(not(windows))]
fn speak_once_with<S, W>(
    program: &'static str,
    text: &str,
    voice: &str,
    speed: f64,
    spawn: S,
    warn: W,
) where
    S: FnOnce(Command) -> std::io::Result<Child>,
    W: Fn(&str),
{
    static UNAVAILABLE: AtomicBool = AtomicBool::new(false);
    if UNAVAILABLE.load(Ordering::Relaxed) {
        return;
    }
    let mut command = local_command(program, text, voice, speed);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // 不 wait：子进程在后台继续，界面立刻恢复响应
    match spawn(command) {
        Ok(child) => super::reap::track(child),
        Err(error) => {
            UNAVAILABLE.store(true, Ordering::Relaxed);
            warn(&format!(
                "系统 TTS 不可用：启动 {program} 失败（{error}），本次运行不再尝试朗读"
            ));
        }
    }
}

/// 非 Windows 的朗读命令：macOS 用 `say`，Linux 用 `espeak-ng` / `spd-say`。
#[cfg(not(windows))]
fn local_command(program: &'static str, text: &str, voice: &str, speed: f64) -> Command {
    let speed = speed.clamp(0.5, 3.0);
    let mut command = Command::new(program);
    match program {
        "say" => {
            if !voice.is_empty() {
                command.arg("-v").arg(voice);
            }
            // say 的语速是「字/分钟」，默认 175
            command.arg("-r").arg((175.0 * speed).round().to_string());
        }
        "spd-say" => {
            // spd-say 的速率是百分比（-100~100），不是字/分钟；-w 会阻塞，不能加。
            if !voice.is_empty() {
                command.arg("-l").arg(voice);
            }
            let percent = ((speed - 1.0) * 100.0).round().clamp(-100.0, 100.0) as i32;
            command.arg("-r").arg(percent.to_string());
        }
        _ => {
            // espeak-ng：-v 是音色、-s 是字/分钟
            if !voice.is_empty() {
                command.arg("-v").arg(voice);
            }
            command.arg("-s").arg((175.0 * speed).round().to_string());
        }
    }
    command.arg(text);
    command
}

/// 系统 TTS 的可用性：`Ok(程序名)` / `Err(原因)`。
///
/// 探测结果在一次运行里只算一次（PATH 运行期不变），每个新词都重扫一遍没有
/// 意义。不可用时在这里写一条 warn——否则用户只听到「没声音」，日志里一条
/// 记录都没有；`tw doctor` 也读这一处结论。
pub(crate) fn availability() -> Result<&'static str, String> {
    static AVAILABILITY: OnceLock<Result<&'static str, String>> = OnceLock::new();
    AVAILABILITY
        .get_or_init(|| {
            let availability = probe_availability();
            if let Err(reason) = &availability {
                crate::logging::warn(format!(
                    "系统 TTS 不可用：{reason}，本次运行不再朗读（tw doctor 可复检）"
                ));
            }
            availability
        })
        .clone()
}

fn probe_availability() -> Result<&'static str, String> {
    #[cfg(windows)]
    return if super::has_program("powershell") {
        Ok("powershell")
    } else {
        Err("PATH 里找不到 powershell".to_string())
    };
    #[cfg(target_os = "macos")]
    return if super::has_program("say") {
        Ok("say")
    } else {
        Err("PATH 里找不到 say".to_string())
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    return select_program(super::has_program)
        .ok_or_else(|| "PATH 里找不到 espeak-ng 与 spd-say".to_string());
    #[cfg(not(any(unix, windows)))]
    return Err("当前平台没有系统 TTS".to_string());
}

/// 在 `espeak-ng` 与 `spd-say` 之间选一个：优先 `espeak-ng`，缺了才回退。
#[cfg(all(unix, not(target_os = "macos")))]
fn select_program(available: impl Fn(&str) -> bool) -> Option<&'static str> {
    ["espeak-ng", "spd-say"]
        .into_iter()
        .find(|program| available(program))
}

/// Windows 的常驻会话。
///
/// 为什么不能每句起一个进程：
/// - 进程创建本身会被安全软件「隐藏执行 PowerShell」规则拦截，每句一次弹窗；
/// - 每句都要重新加载 .NET 与 `System.Speech`（几百毫秒），朗读明显滞后；
/// - 多个 synthesizer 同时出声会互相抢音。
///
/// 因此这里只起一个进程、用 stdin 投喂，并在启动失败或发现进程已死时把
/// `UNAVAILABLE` 置位：本次运行不再重试，避免又变回「每句一次弹窗」。
#[cfg(windows)]
mod session {
    use std::io::{self, Write};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, MutexGuard};

    use super::{ENV_STATUS, SCRIPT, protocol_line, status_file};

    pub(super) struct Session {
        pub(super) child: Child,
        pub(super) stdin: ChildStdin,
        pub(super) voice: String,
    }

    /// 常驻会话。单线程应用里只有主线程会朗读，`Mutex` 只是给 `static` 一个
    /// 合法外壳（测试也可能并发调用）。
    static SESSION: Mutex<Option<Session>> = Mutex::new(None);

    /// 启动失败（例如被安全软件拦截）后，本次运行不再重试。
    static UNAVAILABLE: AtomicBool = AtomicBool::new(false);

    pub(super) fn speak(text: &str, voice: &str, rate: i32) {
        speak_with(
            &SESSION,
            &UNAVAILABLE,
            text,
            voice,
            rate,
            Session::start,
            |message| {
                crate::logging::warn(message);
            },
        );
    }

    /// 朗读实现；`start` / `warn` 可注入，测试用 `cmd /c more` 这种只读 stdin
    /// 的桩进程，避免在 `cargo test` 里真的起 PowerShell。
    ///
    /// 三处失败都写 warn：会话死了、起不来、写不进去。它们此前只置
    /// `UNAVAILABLE`，用户与维护者都只能看到「没声音」，日志里没有证据。
    pub(super) fn speak_with<F, W>(
        slot: &Mutex<Option<Session>>,
        unavailable: &AtomicBool,
        text: &str,
        voice: &str,
        rate: i32,
        start: F,
        warn: W,
    ) where
        F: Fn(&str) -> io::Result<Session>,
        W: Fn(&str),
    {
        if unavailable.load(Ordering::Relaxed) {
            return;
        }
        let mut guard = lock(slot);
        let restart = match guard.as_mut() {
            None => true,
            Some(existing) => match existing.child.try_wait() {
                // 进程还活着：音色没变就复用，变了才重建。
                Ok(None) => existing.voice != voice,
                // 进程已经没了（多半是被安全软件拦掉）：放弃本次运行。
                Ok(Some(status)) => {
                    unavailable.store(true, Ordering::Relaxed);
                    warn(&format!(
                        "系统 TTS 会话已退出（{status}），多半被安全软件拦了 PowerShell；本次运行不再尝试朗读"
                    ));
                    *guard = None;
                    return;
                }
                Err(error) => {
                    unavailable.store(true, Ordering::Relaxed);
                    warn(&format!(
                        "系统 TTS 会话状态检查失败（{error}），本次运行不再尝试朗读"
                    ));
                    *guard = None;
                    return;
                }
            },
        };
        if restart {
            match start(voice) {
                Ok(session) => *guard = Some(session),
                Err(error) => {
                    unavailable.store(true, Ordering::Relaxed);
                    warn(&format!(
                        "系统 TTS 不可用：启动常驻 PowerShell 会话失败（{error}），多半被安全软件拦截；本次运行不再尝试朗读"
                    ));
                    return;
                }
            }
        }
        let Some(session) = guard.as_mut() else {
            return;
        };
        let mut line = protocol_line(rate, text);
        line.push('\n');
        if let Err(error) = session.stdin.write_all(line.as_bytes()) {
            unavailable.store(true, Ordering::Relaxed);
            warn(&format!(
                "系统 TTS 会话写入失败（{error}），本次运行不再尝试朗读"
            ));
            *guard = None;
        }
    }

    fn lock(slot: &Mutex<Option<Session>>) -> MutexGuard<'_, Option<Session>> {
        slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    impl Session {
        fn start(voice: &str) -> io::Result<Session> {
            Self::from_command(command(voice), voice)
        }

        /// 用给定命令起一个会话；命令必须能读 stdin 并逐行处理。
        pub(super) fn from_command(mut command: Command, voice: &str) -> io::Result<Session> {
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let mut child = command.spawn()?;
            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("TTS 子进程没有 stdin"))?;
            Ok(Session {
                child,
                stdin,
                voice: voice.to_string(),
            })
        }
    }

    /// 常驻会话的启动命令。
    pub(super) fn command(voice: &str) -> Command {
        let mut command = Command::new("powershell");
        command.args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT]);
        if !voice.is_empty() {
            // 走环境变量而不是 argv：`-Command` 之后的参数会被 PowerShell 拼进
            // 脚本文本，`$args` 收不到（见 `SCRIPT` 的文档）。
            command.env("TYPEWORDS_TTS_VOICE", voice);
        }
        // 脚本把「音色选不到」写在这里，Rust 下一次朗读前读走并记日志。
        command.env(ENV_STATUS, status_file());
        // 不要用 `-WindowStyle Hidden`：那正是安全软件「隐藏执行 PowerShell」
        // 规则最典型的匹配特征。CREATE_NO_WINDOW 同样不出窗口（与有道播放共用）。
        crate::audio::no_console_window(&mut command);
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_is_mapped_to_speech_rate() {
        assert_eq!(rate(1.0), 0);
        assert_eq!(rate(0.5), -5);
        assert_eq!(rate(0.1), -5, "低于 0.5 的倍速按 0.5 处理");
        assert_eq!(rate(3.0), 10);
        assert_eq!(rate(9.9), 10, "高于 3 的倍速按 3 处理");
    }

    #[test]
    fn protocol_line_keeps_one_line_per_sentence() {
        assert_eq!(protocol_line(0, "hello"), "0|hello");
        assert_eq!(
            protocol_line(-5, "line one\nline two"),
            "-5|line one line two",
            "换行必须压成空格，否则一句话会被拆成两条命令"
        );
        assert_eq!(protocol_line(3, "a|b"), "3|a|b", "文本里的竖线原样保留");
    }

    #[test]
    fn the_session_script_reads_utf8_lines_from_stdin() {
        assert!(SCRIPT.is_ascii(), "脚本必须纯 ASCII");
        assert!(SCRIPT.contains("OpenStandardInput"), "脚本应读 stdin");
        assert!(SCRIPT.contains("UTF8"), "stdin 必须按 UTF-8 解码");
        assert!(SCRIPT.contains("ReadLine"), "按行读取");
        assert!(
            SCRIPT.contains("SpeakAsyncCancelAll"),
            "新句子要打断上一句，避免朗读堆积"
        );
        assert!(
            SCRIPT.contains("TYPEWORDS_TTS_VOICE"),
            "音色走环境变量，不拼进脚本也不追加 argv"
        );
        assert!(
            SCRIPT.contains(ENV_STATUS),
            "音色选不到时要把原因回写给 Rust，否则日志里没有线索"
        );
        assert!(
            SCRIPT.contains("GetInstalledVoices"),
            "选不到指定音色时应退回已安装的英文音色"
        );
    }

    /// 状态文件读到就删：不删的话每个新词都会重复告警一次。
    #[test]
    fn voice_status_is_read_once_then_removed() {
        let path = std::env::temp_dir().join(format!(
            "typewords-tui-tts-test-{}-{}.txt",
            std::process::id(),
            line!()
        ));
        std::fs::write(&path, "Microsoft David Desktop\r\n").expect("应能写状态文件");
        assert_eq!(
            take_voice_status(&path),
            Some("Microsoft David Desktop".to_string())
        );
        assert!(!path.exists(), "读到之后应删掉，避免下次重复告警");

        std::fs::write(&path, "\r\n").expect("应能写空状态文件");
        assert_eq!(take_voice_status(&path), None);
        assert!(!path.exists(), "空状态文件也要删掉");
        assert_eq!(take_voice_status(&path), None, "文件不存在时不应 panic");
    }

    #[cfg(not(windows))]
    #[test]
    fn say_platforms_build_a_per_call_command() {
        let program = if cfg!(target_os = "macos") {
            "say"
        } else {
            "espeak-ng"
        };
        let command = local_command(program, "hello", "Samantha", 1.0);
        assert_eq!(command.get_program(), std::ffi::OsStr::new(program));
    }

    /// Linux 上 `espeak-ng` 优先，缺了才回退 `spd-say`；两个都没有就放弃。
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn espeak_ng_is_preferred_and_spd_say_is_the_fallback() {
        assert_eq!(
            select_program(|program| program == "espeak-ng" || program == "spd-say"),
            Some("espeak-ng")
        );
        assert_eq!(
            select_program(|program| program == "spd-say"),
            Some("spd-say"),
            "没有 espeak-ng 时必须退回 spd-say"
        );
        assert_eq!(select_program(|_| false), None);
    }

    /// `spd-say` 的语速是百分比、语言用 `-l`，与 espeak-ng 的参数完全不同。
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn spd_say_uses_language_and_percent_rate() {
        let args = |speed: f64| -> Vec<String> {
            local_command("spd-say", "hello", "en", speed)
                .get_args()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect()
        };
        let has = |args: &[String], flag: &str, value: &str| {
            args.windows(2)
                .any(|pair| pair[0] == flag && pair[1] == value)
        };
        let slow = args(0.5);
        assert!(has(&slow, "-l", "en"), "语言应走 -l：{slow:?}");
        assert!(has(&slow, "-r", "-50"), "0.5 倍速应映射到 -50%：{slow:?}");
        let fast = args(3.0);
        assert!(has(&fast, "-r", "100"), "3 倍速应映射到 +100%：{fast:?}");
    }

    #[test]
    fn the_script_does_not_ask_for_a_hidden_window() {
        assert!(
            !SCRIPT.contains("WindowStyle"),
            "隐藏窗口是安全软件规则的匹配特征，改用 CREATE_NO_WINDOW"
        );
    }

    #[cfg(windows)]
    #[test]
    fn powershell_is_not_started_with_a_hidden_window() {
        let command = session::command("Microsoft Zira Desktop");
        assert_eq!(command.get_program(), std::ffi::OsStr::new("powershell"));
        let args: Vec<String> = command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|argument| argument == "-NoProfile"));
        assert!(args.iter().any(|argument| argument == "-NonInteractive"));
        assert!(args.iter().any(|argument| argument == "-Command"));
        assert!(args.iter().any(|argument| argument == SCRIPT));
        assert!(
            !args.iter().any(|argument| argument == "-WindowStyle"),
            "隐藏窗口是安全软件规则的匹配特征，改用 CREATE_NO_WINDOW"
        );
        assert!(
            !args
                .iter()
                .any(|argument| argument == "Microsoft Zira Desktop"),
            "音色不能作为 -Command 之后的 argv（会被拼进脚本，$args 取不到）"
        );
        assert!(
            command.get_envs().any(|(key, value)| {
                key == std::ffi::OsStr::new("TYPEWORDS_TTS_VOICE")
                    && value == Some(std::ffi::OsStr::new("Microsoft Zira Desktop"))
            }),
            "音色应通过环境变量 TYPEWORDS_TTS_VOICE 传入"
        );
        assert!(
            command
                .get_envs()
                .any(|(key, _)| key == std::ffi::OsStr::new(ENV_STATUS)),
            "状态文件路径应通过环境变量交给脚本"
        );
    }

    /// 起不来时只警告一次、且不再重试：否则每个新词都会失败一次并刷同一条日志。
    ///
    /// 这个用例会把进程级的 `UNAVAILABLE` 置位，因此它是唯一调用
    /// `speak_once_with` 的用例。
    #[cfg(not(windows))]
    #[test]
    fn a_failed_spawn_is_warned_once_and_stops_retrying() {
        let spawns = std::cell::Cell::new(0usize);
        let warnings = std::cell::RefCell::new(Vec::new());
        speak_once_with(
            "espeak-ng",
            "hello",
            "en",
            1.0,
            |_command| {
                spawns.set(spawns.get() + 1);
                Err(std::io::Error::other("找不到程序"))
            },
            |message| warnings.borrow_mut().push(message.to_string()),
        );
        speak_once_with(
            "espeak-ng",
            "world",
            "en",
            1.0,
            |_command| {
                spawns.set(spawns.get() + 1);
                Err(std::io::Error::other("找不到程序"))
            },
            |_| {},
        );
        assert_eq!(spawns.get(), 1, "失败一次后本次运行不该再试");
        assert_eq!(warnings.borrow().len(), 1, "只应告警一次");
        assert!(
            warnings.borrow()[0].contains("espeak-ng"),
            "告警应点明是哪个程序起不来: {:?}",
            warnings.borrow()
        );
    }

    #[cfg(windows)]
    fn stub_command() -> std::process::Command {
        // 只读 stdin、不输出的进程，充当常驻会话的替身。
        let mut command = std::process::Command::new("cmd");
        command.args(["/c", "more"]);
        command
    }

    #[cfg(windows)]
    #[test]
    fn one_process_serves_many_sentences() {
        use std::cell::Cell;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;

        let slot = Mutex::new(None);
        let unavailable = AtomicBool::new(false);
        let starts = Cell::new(0usize);
        let start = |voice: &str| {
            starts.set(starts.get() + 1);
            session::Session::from_command(stub_command(), voice)
        };
        session::speak_with(&slot, &unavailable, "first", "voice", 0, start, |_| {});
        session::speak_with(&slot, &unavailable, "second", "voice", 0, start, |_| {});
        assert_eq!(starts.get(), 1, "同一个音色只应启动一次进程");
        let mut guard = slot.lock().expect("测试内锁");
        let session = guard.as_mut().expect("会话应存在");
        assert!(
            session.child.try_wait().expect("try_wait").is_none(),
            "桩进程应还活着"
        );
    }

    /// 会话被安全软件杀掉后，下一次朗读要留下一条 warn 并放弃本次运行。
    #[cfg(windows)]
    #[test]
    fn a_dead_session_is_reported_once() {
        use std::cell::{Cell, RefCell};
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};

        let slot = Mutex::new(None);
        let unavailable = AtomicBool::new(false);
        let starts = Cell::new(0usize);
        let warnings: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let start = |voice: &str| {
            starts.set(starts.get() + 1);
            session::Session::from_command(stub_command(), voice)
        };
        let warn = |message: &str| warnings.borrow_mut().push(message.to_string());
        session::speak_with(&slot, &unavailable, "first", "voice", 0, start, warn);
        {
            let mut guard = slot.lock().expect("测试内锁");
            let session = guard.as_mut().expect("会话应存在");
            session.child.kill().expect("应能结束桩进程");
            session.child.wait().expect("应能回收桩进程");
        }
        session::speak_with(&slot, &unavailable, "second", "voice", 0, start, warn);

        assert!(
            unavailable.load(Ordering::Relaxed),
            "会话死掉后应放弃本次运行"
        );
        assert_eq!(warnings.borrow().len(), 1, "应留下一条可定位的告警");
        assert!(
            warnings.borrow()[0].contains("安全软件"),
            "告警应提示多半被安全软件拦了: {:?}",
            warnings.borrow()
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_voice_change_restarts_the_process() {
        use std::cell::Cell;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;

        let slot = Mutex::new(None);
        let unavailable = AtomicBool::new(false);
        let starts = Cell::new(0usize);
        let start = |voice: &str| {
            starts.set(starts.get() + 1);
            session::Session::from_command(stub_command(), voice)
        };
        session::speak_with(&slot, &unavailable, "first", "voice-a", 0, start, |_| {});
        session::speak_with(&slot, &unavailable, "second", "voice-b", 0, start, |_| {});
        assert_eq!(starts.get(), 2, "换音色需要重建会话");
    }
}
