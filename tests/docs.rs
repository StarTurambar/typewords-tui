//! 文档一致性检查：README、CHANGELOG.md 与 docs/ 中的相对链接必须指向真实存在的文件，
//! 链接里的 `#锚点` 必须命中目标文档的标题，docs/README.md 必须登记 docs/ 下的全部 Markdown 文档，CHANGELOG.md 必须遵循
//! Keep a Changelog 且是发布说明的唯一来源。
//!
//! 检查只依赖本地文件系统，随 `cargo test` 在所有平台运行，防止文档重构后留下死链。

use std::fs;
use std::path::{Path, PathBuf};

use typewords_tui::app::{
    AdvFsrsRow, BoolSetting, EditTarget, SETTING_ROWS, SettingKind, weight_label, weight_text,
};
use typewords_tui::crash::LOG_TAIL_LINES;
use typewords_tui::domain::constants::{
    DEFAULT_PER_DAY, GROUP_SIZE, PRACTICE_MODES, SIMPLE_WORDS, practice_mode_name,
};
use typewords_tui::domain::flow::BUILTIN_FLOW_MODES;
use typewords_tui::domain::fsrs::{default_w, weight_bounds};
use typewords_tui::domain::i18n::tr;
use typewords_tui::domain::shortcut::ShortcutAction;
use typewords_tui::domain::types::{FsrsParameters, SettingState};
use typewords_tui::store::FileStore;
use typewords_tui::theme::{ThemeRegistry, builtin_specs};
use typewords_tui::ui::settings::SECTIONS;
use typewords_tui::ui::stats::RECENT_DAYS;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn markdown_files(root: &Path) -> Vec<PathBuf> {
    // 仓库根的 Markdown 一起校验：逐个点名会漏掉新加的根文档
    // （CONTRIBUTING.md 就曾因此完全不在检查范围内）。
    let mut files: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "md") {
                files.push(path);
            }
        }
    }
    collect_markdown(&root.join("docs"), &mut files);
    files.sort();
    files.into_iter().filter(|path| path.is_file()).collect()
}

fn collect_markdown(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_markdown(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "md") {
            out.push(path);
        }
    }
}

/// 提取 Markdown 行内链接（`[text](target)` / `![alt](target)`）的目标；
/// 跳过围栏代码块，避免把示例里的链接当成真实链接。
fn markdown_link_targets(content: &str) -> Vec<String> {
    let mut visible = String::new();
    let mut in_fence = false;
    for line in content.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            visible.push_str(line);
            visible.push('\n');
        }
    }

    let bytes = visible.as_bytes();
    let mut targets = Vec::new();
    let mut cursor = 0;
    while cursor + 1 < bytes.len() {
        if bytes[cursor] != b']' || bytes[cursor + 1] != b'(' {
            cursor += 1;
            continue;
        }
        let start = cursor + 2;
        let Some(offset) = visible[start..].find(')') else {
            break;
        };
        let target = visible[start..start + offset]
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>');
        if !target.is_empty() {
            targets.push(target.to_string());
        }
        cursor = start + offset + 1;
    }
    targets
}

fn is_external(target: &str) -> bool {
    target.starts_with("http://")
        || target.starts_with("https://")
        || target.starts_with("mailto:")
        || target.starts_with("tel:")
        || target.starts_with("data:")
        || target.starts_with('#')
}

/// 把链接解析为仓库内的路径；外部链接与纯锚点返回 `None`。
fn resolve_link(root: &Path, document: &Path, target: &str) -> Option<PathBuf> {
    if is_external(target) {
        return None;
    }
    let path = target.split(['#', '?']).next().unwrap_or("").trim();
    if path.is_empty() {
        return None;
    }
    if let Some(absolute) = path.strip_prefix('/') {
        return Some(root.join(absolute));
    }
    let base = document.parent().unwrap_or(root);
    Some(base.join(path))
}

/// 把标题文本转成 GitHub 风格的锚点：小写、去掉 Markdown 标记与标点、空格转连字符。
fn slugify(heading: &str) -> String {
    let mut out = String::new();
    for ch in heading.to_lowercase().chars() {
        if matches!(ch, '`' | '*' | '[' | ']' | '(' | ')') {
            continue;
        }
        if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if ch.is_whitespace() {
            out.push('-');
        }
    }
    out
}

/// 收集文档内全部标题锚点；重名标题按 GitHub 的规则追加 `-1`、`-2`。
fn heading_slugs(content: &str) -> Vec<String> {
    let mut slugs: Vec<String> = Vec::new();
    let mut in_fence = false;
    for line in content.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let Some(rest) = line.trim_start().strip_prefix('#') else {
            continue;
        };
        let extra = rest.chars().take_while(|ch| *ch == '#').count();
        let Some(text) = rest[extra..].strip_prefix(' ') else {
            continue;
        };
        let base = slugify(text.trim());
        let mut candidate = base.clone();
        let mut suffix = 1;
        while slugs.contains(&candidate) {
            candidate = format!("{base}-{suffix}");
            suffix += 1;
        }
        slugs.push(candidate);
    }
    slugs
}

#[test]
fn markdown_relative_links_point_to_existing_files() {
    let root = repo_root();
    let mut broken = Vec::new();
    for document in markdown_files(&root) {
        let content = fs::read_to_string(&document).unwrap_or_default();
        for target in markdown_link_targets(&content) {
            let Some(resolved) = resolve_link(&root, &document, &target) else {
                continue;
            };
            if !resolved.exists() {
                let from = document.strip_prefix(&root).unwrap_or(document.as_path());
                broken.push(format!("{}: {target}", from.display()));
            }
        }
    }
    assert!(
        broken.is_empty(),
        "以下文档链接指向不存在的文件（共 {} 条）：\n{}",
        broken.len(),
        broken.join("\n")
    );
}

#[test]
fn markdown_anchors_point_to_existing_headings() {
    let root = repo_root();
    let mut broken = Vec::new();
    for document in markdown_files(&root) {
        let content = fs::read_to_string(&document).unwrap_or_default();
        for target in markdown_link_targets(&content) {
            let Some((path, fragment)) = target.split_once('#') else {
                continue;
            };
            if is_external(path) {
                continue;
            }
            let fragment = fragment.split('?').next().unwrap_or(fragment);
            if fragment.is_empty() {
                continue;
            }
            let resolved = if path.is_empty() {
                document.clone()
            } else {
                match resolve_link(&root, &document, path) {
                    Some(resolved) if resolved.extension().is_some_and(|ext| ext == "md") => {
                        resolved
                    }
                    _ => continue,
                }
            };
            // 文件缺失由链接测试负责报错，这里只判锚点。
            let Ok(target_content) = fs::read_to_string(&resolved) else {
                continue;
            };
            if !heading_slugs(&target_content)
                .iter()
                .any(|slug| slug == fragment)
            {
                let from = document.strip_prefix(&root).unwrap_or(document.as_path());
                broken.push(format!("{}: {target}", from.display()));
            }
        }
    }
    assert!(
        broken.is_empty(),
        "以下文档锚点指向不存在的标题（共 {} 条）：\n{}",
        broken.len(),
        broken.join("\n")
    );
}

#[test]
fn docs_index_lists_every_document() {
    let root = repo_root();
    let index = fs::read_to_string(root.join("docs/README.md")).expect("docs/README.md 应存在");
    let docs_dir = root.join("docs");
    let mut missing = Vec::new();
    for document in markdown_files(&root) {
        let Ok(relative) = document.strip_prefix(&docs_dir) else {
            continue;
        };
        if relative == Path::new("README.md") {
            continue;
        }
        let relative = relative.to_string_lossy().replace('\\', "/");
        if !index.contains(&format!("]({relative})")) {
            missing.push(relative);
        }
    }
    assert!(
        missing.is_empty(),
        "docs/README.md 未登记以下文档：\n{}",
        missing.join("\n")
    );
}

/// 从 Cargo.toml 的 [package] 段读取 version。
fn package_version(root: &Path) -> String {
    let cargo = fs::read_to_string(root.join("Cargo.toml")).expect("Cargo.toml 应存在");
    let mut in_package = false;
    for line in cargo.lines() {
        let line = line.trim();
        if line == "[package]" {
            in_package = true;
            continue;
        }
        if in_package && line.starts_with('[') {
            break;
        }
        if in_package && let Some(value) = line.strip_prefix("version = ") {
            return value.trim().trim_matches('"').to_string();
        }
    }
    panic!("Cargo.toml 的 [package] 段应有 version");
}

/// 文档里的「对应版本」必须与 Cargo.toml 一致，避免发版后文档仍写旧版本。
#[test]
fn docs_version_matches_cargo_version() {
    let root = repo_root();
    let version = package_version(&root);
    let index = fs::read_to_string(root.join("docs/README.md")).expect("docs/README.md 应存在");
    let expected = format!("typewords-tui {version}");
    assert!(
        index.contains(&expected),
        "docs/README.md 的「对应版本」应包含 {expected}（Cargo.toml 当前版本）"
    );
}

/// 收集文档中提到的 src/...rs 路径（只取 ASCII 路径片段）。
fn source_paths(content: &str) -> Vec<String> {
    let bytes = content.as_bytes();
    let mut paths = Vec::new();
    let mut cursor = 0;
    while cursor + 4 <= bytes.len() {
        if &bytes[cursor..cursor + 4] == b"src/" {
            let start = cursor;
            let mut end = cursor + 4;
            while end < bytes.len() {
                let byte = bytes[end];
                if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'/' | b'.' | b'-') {
                    end += 1;
                } else {
                    break;
                }
            }
            let candidate = &content[start..end];
            // `src/...rs` 这类带省略号的写法是占位符（描述「引用源码」规则时用），不是真实路径。
            if candidate.ends_with(".rs") && !candidate.contains("...") {
                paths.push(candidate.to_string());
            }
            cursor = end;
        } else {
            cursor += 1;
        }
    }
    paths
}

/// 文档引用的源码文件必须存在：重命名模块后，旧路径会在这里立刻暴露。
#[test]
fn referenced_source_paths_exist() {
    let root = repo_root();
    let mut broken = Vec::new();
    for document in markdown_files(&root) {
        let content = fs::read_to_string(&document).unwrap_or_default();
        for path in source_paths(&content) {
            if !root.join(&path).is_file() {
                let from = document.strip_prefix(&root).unwrap_or(document.as_path());
                broken.push(format!("{}: {path}", from.display()));
            }
        }
    }
    assert!(
        broken.is_empty(),
        "以下文档引用的源码路径不存在（共 {} 条）：\n{}",
        broken.len(),
        broken.join("\n")
    );
}

/// 从文本中挑出形如 `x86_64-unknown-linux-musl` 的 Rust target triple。
fn release_targets(content: &str) -> Vec<String> {
    let mut targets: Vec<String> = Vec::new();
    for token in content.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))) {
        let known_suffix = ["-gnu", "-musl", "-msvc", "-darwin"]
            .iter()
            .any(|suffix| token.ends_with(suffix));
        if known_suffix
            && token.matches('-').count() >= 2
            && !targets.iter().any(|known| known.as_str() == token)
        {
            targets.push(token.to_string());
        }
    }
    targets
}

/// 发布矩阵里的每个构建目标都要写进 README 与使用手册的平台支持表，
/// 并且发布格式统一为 tar.gz + sha256（含聚合的 SHA256SUMS）。
#[test]
fn release_targets_and_checksums_are_documented() {
    let root = repo_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect(".github/workflows/release.yml 应存在");

    let targets = release_targets(&workflow);
    assert!(
        !targets.is_empty(),
        "release.yml 应至少声明一个构建目标（target triple）"
    );
    assert!(
        workflow.contains(".tar.gz") && workflow.contains("SHA256SUMS"),
        "release.yml 应统一产出 tar.gz，并生成聚合校验文件 SHA256SUMS"
    );

    assert!(
        !workflow.contains(".zip"),
        "release.yml 应统一产出 tar.gz，不应再产出 zip 发布包"
    );

    for document in ["README.md", "docs/usage.md"] {
        let content = fs::read_to_string(root.join(document)).expect("文档应存在");
        assert!(
            content.contains("tar.gz"),
            "{document} 应说明发布包为 tar.gz"
        );
        for target in &targets {
            assert!(
                content.contains(target.as_str()),
                "{document} 未写明发布目标 {target}（见 .github/workflows/release.yml）"
            );
            let archive = format!("typewords-tui-vX.Y.Z-{target}.tar.gz");
            assert!(
                content.contains(&archive),
                "{document} 未写明归档名模板 {archive}"
            );
        }
    }

    // 发布流程写在开发指南里，改 matrix 时开发文档不能落后。
    let development =
        fs::read_to_string(root.join("docs/development.md")).expect("docs/development.md 应存在");
    for target in &targets {
        assert!(
            development.contains(target.as_str()),
            "docs/development.md 未写明发布目标 {target}"
        );
    }

    let usage = fs::read_to_string(root.join("docs/usage.md")).expect("docs/usage.md 应存在");
    assert!(
        usage.contains("SHA256SUMS"),
        "docs/usage.md 应说明聚合校验文件 SHA256SUMS 的用法"
    );
}

/// 行级切分 workflow 的 jobs: 段：返回 (作业名, 该作业的原始行)。
/// 只需要看懂本仓库这两个 workflow（作业名缩进 2 格、needs / run 在作业内），不引入 YAML 依赖。
fn workflow_jobs(workflow: &str) -> Vec<(String, Vec<String>)> {
    let mut jobs: Vec<(String, Vec<String>)> = Vec::new();
    let mut in_jobs = false;
    let mut current: Option<(String, Vec<String>)> = None;
    for line in workflow.lines() {
        let line = line.trim_end();
        if line.trim() == "jobs:" {
            in_jobs = true;
            continue;
        }
        if !in_jobs {
            continue;
        }
        if !line.is_empty() && !line.starts_with(' ') {
            in_jobs = false;
            jobs.extend(current.take());
            continue;
        }
        if let Some(header) = line.strip_prefix("  ")
            && !header.starts_with(' ')
            && let Some(name) = header.strip_suffix(':')
        {
            jobs.extend(current.take());
            current = Some((name.trim().to_string(), Vec::new()));
            continue;
        }
        if let Some((_, lines)) = current.as_mut() {
            lines.push(line.to_string());
        }
    }
    jobs.extend(current.take());
    jobs
}

/// 作业里 cargo ... 形式的检查命令（跳过注释行），按出现顺序去重。
fn cargo_commands(lines: &[String]) -> Vec<String> {
    let mut commands: Vec<String> = Vec::new();
    for line in lines {
        let mut text = line.trim();
        if text.starts_with('#') {
            continue;
        }
        if let Some(rest) = text.strip_prefix("- ") {
            text = rest.trim();
        }
        if let Some(rest) = text.strip_prefix("run:") {
            text = rest.trim();
        }
        if text.starts_with("cargo ") && !commands.iter().any(|known| known == text) {
            commands.push(text.to_string());
        }
    }
    commands
}

/// 读取作业的 needs：支持 needs: a、needs: [a, b] 与换行列表三种写法。
fn job_needs(lines: &[String]) -> Vec<String> {
    for (index, line) in lines.iter().enumerate() {
        let Some(rest) = line.trim().strip_prefix("needs:") else {
            continue;
        };
        let rest = rest.trim();
        if rest.starts_with('[') {
            return rest
                .trim_matches(|c| c == '[' || c == ']')
                .split(',')
                .map(|item| item.trim().trim_matches('"').to_string())
                .filter(|item| !item.is_empty())
                .collect();
        }
        if rest.is_empty() {
            return lines[index + 1..]
                .iter()
                .map_while(|follow| follow.trim().strip_prefix("- "))
                .map(|item| item.trim().trim_matches('"').to_string())
                .collect();
        }
        return vec![rest.trim_matches('"').to_string()];
    }
    Vec::new()
}

/// 发布前必须跑完整套检查：打包只能发生在 fmt / clippy / test 全绿之后。
///
/// 这是「推 tag 就发版」那道缺口的回归测试：release.yml 的 package 作业必须显式依赖
/// 跑过与 ci.yml 相同命令的作业，且 release 作业必须依赖 package。
#[test]
fn release_runs_the_ci_suite_before_packaging() {
    let root = repo_root();
    let ci = fs::read_to_string(root.join(".github/workflows/ci.yml"))
        .expect(".github/workflows/ci.yml 应存在");
    let release = fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect(".github/workflows/release.yml 应存在");

    let ci_commands: Vec<String> = workflow_jobs(&ci)
        .iter()
        .flat_map(|(_, lines)| cargo_commands(lines))
        .collect();
    assert!(
        !ci_commands.is_empty(),
        "ci.yml 应声明至少一条 cargo 检查命令"
    );

    let release_jobs = workflow_jobs(&release);
    let mut verify_names: Vec<String> = Vec::new();
    let mut verify_commands: Vec<String> = Vec::new();
    for (name, lines) in &release_jobs {
        if name.starts_with("verify") {
            verify_names.push(name.clone());
            verify_commands.extend(cargo_commands(lines));
        }
    }
    assert!(
        !verify_names.is_empty(),
        "release.yml 应在打包前用 verify* 作业跑一遍检查"
    );
    for command in &ci_commands {
        assert!(
            verify_commands.contains(command),
            "release.yml 的 verify 作业缺少 ci.yml 的命令「{command}」：推 tag 前必须先跑完整套 CI"
        );
    }

    let package = release_jobs
        .iter()
        .find(|(name, _)| name == "package")
        .expect("release.yml 应有 package 作业");
    let package_needs = job_needs(&package.1);
    for name in &verify_names {
        assert!(
            package_needs.contains(name),
            "package 必须 needs: {name}，否则测试红灯也会照常打包发布"
        );
    }

    let publish = release_jobs
        .iter()
        .find(|(name, _)| name == "release")
        .expect("release.yml 应有 release 作业");
    assert!(
        job_needs(&publish.1).iter().any(|dep| dep == "package"),
        "release 作业必须 needs: package，不能绕过打包与冒烟"
    );
}

/// 跨平台盲区（issue #22 X-5）：macOS 此前只在发版 tag 的 package 里被编译 + 冒烟，
/// musl 只打包不编译测试代码。这里钉住两边：测试矩阵必须有 macOS，musl 目标要编译测试。
#[test]
fn test_matrix_covers_macos_and_musl_compiles_tests() {
    let root = repo_root();
    let ci = fs::read_to_string(root.join(".github/workflows/ci.yml"))
        .expect(".github/workflows/ci.yml 应存在");
    let release = fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect(".github/workflows/release.yml 应存在");

    let ci_jobs = workflow_jobs(&ci);
    let ci_test = ci_jobs
        .iter()
        .find(|(name, _)| name == "test")
        .expect("ci.yml 应有 test 作业");
    assert!(
        ci_test.1.iter().any(|line| line.contains("macos-latest")),
        "ci.yml 的 test 矩阵应包含 macos-latest：macOS 专属代码与数据目录行为需要真机测试"
    );

    let release_jobs = workflow_jobs(&release);
    let verify_test = release_jobs
        .iter()
        .find(|(name, _)| name == "verify-test")
        .expect("release.yml 应有 verify-test 作业");
    assert!(
        verify_test
            .1
            .iter()
            .any(|line| line.contains("macos-latest")),
        "release.yml 的 verify-test 矩阵应与 ci.yml 一样包含 macos-latest"
    );

    let package = release_jobs
        .iter()
        .find(|(name, _)| name == "package")
        .expect("release.yml 应有 package 作业");
    assert!(
        package
            .1
            .iter()
            .any(|line| line.contains("--target x86_64-unknown-linux-musl --no-run")),
        "musl 目标应编译一遍测试代码（cargo test --no-run），否则测试代码从未在静态目标下编译过"
    );
}

/// MSRV 不能只写在 `Cargo.toml` 与文档里（issue #22 F5）：其余作业都用当前 stable，
/// stable 绿灯证明不了 1.90 还能编译。ci.yml 的 `msrv` 作业必须固定用 `rust-version`
/// 声明的版本，release.yml 也要在同一个版本上编一遍。
#[test]
fn msrv_is_guarded_by_ci() {
    let root = repo_root();
    let cargo = fs::read_to_string(root.join("Cargo.toml")).expect("Cargo.toml 应存在");
    let rust_version = cargo
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("rust-version = "))
        .map(|value| value.trim().trim_matches('"').to_string())
        .expect("Cargo.toml 的 [package] 段应有 rust-version");
    assert!(
        !rust_version.is_empty(),
        "Cargo.toml 的 rust-version 不能为空"
    );

    let toolchain = format!("dtolnay/rust-toolchain@{rust_version}");
    let check = "cargo check --locked --all-targets";
    let check_line = format!("- run: {check}");

    let ci = fs::read_to_string(root.join(".github/workflows/ci.yml"))
        .expect(".github/workflows/ci.yml 应存在");
    let ci_jobs = workflow_jobs(&ci);
    let msrv = ci_jobs
        .iter()
        .find(|(name, _)| name == "msrv")
        .expect("ci.yml 应有 msrv 作业：没有它，rust-version 声明的 MSRV 永远不被验证");
    assert!(
        msrv.1.iter().any(|line| line.contains(&toolchain)),
        "ci.yml 的 msrv 作业应固定用 {toolchain}（与 Cargo.toml 的 rust-version 一致）"
    );
    assert!(
        msrv.1.iter().any(|line| line.trim() == check_line),
        "ci.yml 的 msrv 作业应跑 `{check}`：只编译依赖树不够，测试代码也要能编"
    );
    assert!(
        msrv.1.iter().any(|line| line
            .trim()
            .starts_with(&format!("name: msrv ({rust_version}"))),
        "ci.yml 的 msrv 作业显示名应带版本号（msrv ({rust_version})）：升 rust-version 时不能留在旧数字"
    );
    assert!(
        msrv.1.iter().any(|line| line.contains("windows-latest")),
        "msrv 也要覆盖 Windows：`#[cfg(windows)]` 代码的 MSRV 可编译性同样需要门禁"
    );

    let release = fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect(".github/workflows/release.yml 应存在");
    let release_jobs = workflow_jobs(&release);
    let verify_msrv = release_jobs
        .iter()
        .find(|(name, lines)| {
            name.starts_with("verify") && lines.iter().any(|line| line.contains(&toolchain))
        })
        .expect("release.yml 的 verify 作业应在声明的 MSRV 上编一遍");
    assert!(
        verify_msrv.1.iter().any(|line| line.trim() == check_line),
        "release.yml 的 MSRV 校验作业应跑 `{check}`"
    );
    assert!(
        verify_msrv
            .1
            .iter()
            .any(|line| line.contains(&format!("verify (msrv {rust_version}"))),
        "release.yml 的 MSRV 作业显示名应带版本号"
    );
    assert!(
        verify_msrv
            .1
            .iter()
            .any(|line| line.contains("windows-latest")),
        "release.yml 的 MSRV 作业也应覆盖 Windows"
    );
}

/// 从 Cargo.toml 的 [package] 段读取 repository，用于核对 CHANGELOG.md 底部的链接定义。
fn package_repository(root: &Path) -> String {
    let cargo = fs::read_to_string(root.join("Cargo.toml")).expect("Cargo.toml 应存在");
    let mut in_package = false;
    for line in cargo.lines() {
        let line = line.trim();
        if line == "[package]" {
            in_package = true;
            continue;
        }
        if in_package && line.starts_with('[') {
            break;
        }
        if in_package && let Some(value) = line.strip_prefix("repository = ") {
            return value.trim().trim_matches('"').to_string();
        }
    }
    panic!("Cargo.toml 的 [package] 段应有 repository");
}

/// CHANGELOG.md 的一个版本小节。
struct ChangelogSection {
    /// `Unreleased` 或形如 `0.3.3` 的版本号。
    version: String,
    /// 发布日期；`[Unreleased]` 为 `None`。
    date: Option<String>,
    /// 小节正文（不含标题行与文件底部的链接定义）。
    body: Vec<String>,
}

/// 按 `## [版本]` 标题切出小节；文件底部的链接定义（`[0.3.3]: https://…`）不计入正文。
fn changelog_sections(content: &str) -> Vec<ChangelogSection> {
    let mut sections: Vec<ChangelogSection> = Vec::new();
    for line in content.lines() {
        let line = line.trim_end();
        let heading = line
            .strip_prefix("## [")
            .and_then(|rest| rest.find(']').map(|end| (rest, end)));
        if let Some((rest, end)) = heading {
            let tail = rest[end + 1..].trim();
            let date = tail.strip_prefix('-').map(|date| date.trim().to_string());
            sections.push(ChangelogSection {
                version: rest[..end].to_string(),
                date,
                body: Vec::new(),
            });
            continue;
        }
        if let Some(section) = sections.last_mut() {
            // 底部的链接定义（`[0.3.3]: https://…`）不属于任何版本小节。
            if line.starts_with('[') && line.contains("]: ") {
                continue;
            }
            section.body.push(line.to_string());
        }
    }
    sections
}

/// 日历日期：只做格式与取值范围检查，够用即可。
fn is_iso_date(date: &str) -> bool {
    if !date.is_ascii() || date.len() != 10 {
        return false;
    }
    let bytes = date.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let Ok(year) = date[0..4].parse::<u32>() else {
        return false;
    };
    let Ok(month) = date[5..7].parse::<u32>() else {
        return false;
    };
    let Ok(day) = date[8..10].parse::<u32>() else {
        return false;
    };
    year >= 2020 && (1..=12).contains(&month) && (1..=31).contains(&day)
}

/// 解析 `x.y.z`，用于校验版本严格倒序。
fn semver_key(version: &str) -> Option<(u64, u64, u64)> {
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    Some((
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
    ))
}

/// CHANGELOG.md 必须遵循 Keep a Changelog：`[Unreleased]` 打头、版本从新到旧、
/// 日期合法、分类只用标准六类、最新版本与 Cargo.toml 一致、最早版本 0.1.0 不能丢。
#[test]
fn changelog_follows_keep_a_changelog() {
    const CATEGORIES: [&str; 6] = ["新增", "变更", "弃用", "移除", "修复", "安全"];

    let root = repo_root();
    let content = fs::read_to_string(root.join("CHANGELOG.md")).expect("仓库根应有 CHANGELOG.md");

    let title = content
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim();
    assert_eq!(title, "# 变更日志", "CHANGELOG.md 的标题应为 `# 变更日志`");
    assert!(
        content.contains("Keep a Changelog") && content.contains("keepachangelog.com"),
        "CHANGELOG.md 应说明格式来自 Keep a Changelog 并链到规范"
    );
    assert!(
        content.contains("语义化版本"),
        "CHANGELOG.md 应说明版本号遵循语义化版本"
    );

    let sections = changelog_sections(&content);
    assert!(
        sections.len() >= 2,
        "CHANGELOG.md 应至少有 [Unreleased] 与一个已发布版本"
    );
    assert_eq!(
        sections[0].version, "Unreleased",
        "[Unreleased] 应排在最前面，新改动先记在这里"
    );
    assert!(sections[0].date.is_none(), "[Unreleased] 不带发布日期");

    for section in &sections {
        for line in &section.body {
            let Some(heading) = line.strip_prefix("### ") else {
                continue;
            };
            assert!(
                CATEGORIES.contains(&heading.trim()),
                "{} 使用了非 Keep a Changelog 的分类「{}」，只能用：{}",
                section.version,
                heading.trim(),
                CATEGORIES.join(" / ")
            );
        }
        if section.version == "Unreleased" {
            continue;
        }
        assert!(
            section.body.iter().any(|line| line.starts_with("- ")),
            "{} 下没有任何条目：发版时把 [Unreleased] 里的改动移到这里",
            section.version
        );
        let date = section.date.as_deref().unwrap_or_else(|| {
            panic!(
                "{} 缺少发布日期，标题应写成 `## [{}] - YYYY-MM-DD`",
                section.version, section.version
            )
        });
        assert!(
            is_iso_date(date),
            "{} 的发布日期「{}」不是 YYYY-MM-DD",
            section.version,
            date
        );
    }

    // 版本必须从新到旧排列、没有重复，且最早的一版是 0.1.0（历史不能缺失）。
    let mut previous_version: Option<(u64, u64, u64)> = None;
    let mut previous_date: Option<String> = None;
    let mut versions: Vec<&str> = Vec::new();
    for section in sections.iter().skip(1) {
        let version = section.version.as_str();
        let key =
            semver_key(version).unwrap_or_else(|| panic!("版本号「{version}」不是 x.y.z 形式"));
        if let Some(previous) = previous_version {
            assert!(
                key < previous,
                "版本应从新到旧排列：{version} 排在更新的版本之后"
            );
        }
        let date = section.date.clone().unwrap_or_default();
        if let Some(previous) = previous_date.as_deref() {
            assert!(
                date.as_str() <= previous,
                "{version} 的发布日期 {date} 比更新版本还晚，版本小节应从新到旧"
            );
        }
        previous_version = Some(key);
        previous_date = Some(date);
        versions.push(version);
    }

    let cargo_version = package_version(&root);
    assert_eq!(
        versions.first().copied(),
        Some(cargo_version.as_str()),
        "CHANGELOG.md 最新的已发布版本应与 Cargo.toml 的 version 一致：发版时先把 [Unreleased] 的条目移到 `## [{cargo_version}]` 下"
    );
    assert_eq!(
        versions.last().copied(),
        Some("0.1.0"),
        "CHANGELOG.md 必须保留最早版本 0.1.0 的记录，早期历史不能缺失"
    );

    // 每个版本小节在文件底部都有一行链接定义：与上一版的比对（最早一版指向 Release 页）。
    let repository = package_repository(&root);
    let unreleased = format!("[Unreleased]: {repository}/compare/v{}...HEAD", versions[0]);
    assert!(
        content.contains(&unreleased),
        "CHANGELOG.md 底部缺少链接定义：{unreleased}"
    );
    for (index, version) in versions.iter().enumerate() {
        let expected = match versions.get(index + 1) {
            Some(previous) => format!("[{version}]: {repository}/compare/v{previous}...v{version}"),
            None => format!("[{version}]: {repository}/releases/tag/v{version}"),
        };
        assert!(
            content.contains(&expected),
            "CHANGELOG.md 底部缺少链接定义：{expected}"
        );
    }
}

/// 发布说明只能有一个来源：CHANGELOG.md。release.yml 不得回退到单独目录或
/// `--generate-notes`，且打包前就要拦住「忘了写变更日志」的 tag。
#[test]
fn release_notes_come_from_the_changelog() {
    let root = repo_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect(".github/workflows/release.yml 应存在");
    assert!(
        workflow.contains("CHANGELOG.md"),
        "release.yml 的发布说明应来自 CHANGELOG.md"
    );
    assert!(
        workflow.contains("scripts/changelog.sh"),
        "release.yml 应调用 scripts/changelog.sh 提取发布说明，避免在 YAML 里再写一份解析逻辑"
    );
    assert!(
        !workflow.contains(".github/release-notes"),
        "发布说明只允许一个来源：release.yml 不得再读取 .github/release-notes/（该目录已冻结为历史归档）"
    );
    assert!(
        !workflow.contains("--generate-notes"),
        "发布说明必须来自 CHANGELOG.md，不能退回 --generate-notes"
    );

    let jobs = workflow_jobs(&workflow);
    let guard = jobs
        .iter()
        .find(|(name, _)| name == "guard")
        .expect("release.yml 应有 guard 作业");
    assert!(
        guard.1.iter().any(|line| line.contains("changelog.sh")),
        "guard 作业应校验 CHANGELOG.md 里有该版本的条目，否则忘写变更日志也能发版"
    );

    let script =
        fs::read_to_string(root.join("scripts/changelog.sh")).expect("scripts/changelog.sh 应存在");
    assert!(
        script.starts_with("#!/usr/bin/env bash"),
        "scripts/changelog.sh 应是 bash 脚本"
    );
    assert!(
        script.contains("set -euo pipefail"),
        "scripts/changelog.sh 应开启 set -euo pipefail"
    );

    // 历史公告若还留在仓库里，只能是冻结的归档：必须写明唯一来源是 CHANGELOG.md。
    let legacy = root.join(".github/release-notes");
    if legacy.is_dir() {
        let readme = fs::read_to_string(legacy.join("README.md")).expect(
            ".github/release-notes/ 只保留历史归档，需要 README.md 说明唯一来源是 CHANGELOG.md",
        );
        assert!(
            readme.contains("CHANGELOG.md"),
            ".github/release-notes/README.md 应指向 CHANGELOG.md"
        );
    }
}

/// guard 不能把「changelog.sh 失败」当成「[Unreleased] 已清空」（issue #22 F7）：
/// 判定逻辑抽在 scripts/check-unreleased.sh 里（tests/changelog_script.rs 直接跑它，
/// 断言 0 / 1 / 2 / 3 四个结果），guard 只负责调用且不吞 stderr。这里钉住调用点，
/// 防止有人把分支逻辑抄回 YAML——YAML 里的分支没法被测试覆盖。
#[test]
fn release_guard_uses_the_check_unreleased_script() {
    let root = repo_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect(".github/workflows/release.yml 应存在");
    let jobs = workflow_jobs(&workflow);
    let guard = jobs
        .iter()
        .find(|(name, _)| name == "guard")
        .expect("release.yml 应有 guard 作业");
    let text = guard.1.join("\n");
    assert!(
        guard
            .1
            .iter()
            .any(|line| line.trim() == "run: bash scripts/check-unreleased.sh"),
        "guard 应真正执行 scripts/check-unreleased.sh（注释里出现不算）：判定逻辑放在可执行脚本里才能被测试覆盖"
    );
    assert!(
        !text.contains("continue-on-error") && !text.contains("|| true"),
        "guard 不能把判定失败吞掉（continue-on-error / || true）"
    );
    assert!(
        !text.contains("2>/dev/null"),
        "guard 不能吞掉 changelog.sh / check-unreleased.sh 的 stderr：失败原因要留在日志里"
    );
    assert!(
        !text.contains("if bash scripts/changelog.sh unreleased"),
        "guard 不应再靠 `if changelog.sh unreleased; then 还有条目` 的写法：脚本失败会被误判成已清空"
    );

    let script = fs::read_to_string(root.join("scripts/check-unreleased.sh"))
        .expect("scripts/check-unreleased.sh 应存在");
    assert!(
        script.starts_with("#!/usr/bin/env bash"),
        "scripts/check-unreleased.sh 应是 bash 脚本"
    );
    assert!(
        script.contains("set -euo pipefail"),
        "scripts/check-unreleased.sh 应开启 set -euo pipefail"
    );
    assert!(
        script.contains("changelog.sh"),
        "scripts/check-unreleased.sh 应复用 scripts/changelog.sh 的解析，不要另写一份"
    );
}

/// 归档数断言不能 grep workflow 自身的缩进（issue #22 F8）：matrix 的写法或缩进一变，
/// `grep -c '^          - target: '` 就数成 0 或错值。现在由 package 作业为每个 target
/// 落一份 manifest，release 作业按 manifest 核对归档。
#[test]
fn archive_count_comes_from_package_manifests() {
    let root = repo_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect(".github/workflows/release.yml 应存在");
    assert!(
        !workflow.contains("grep -c '^          - target: '"),
        "release.yml 不应再 grep 自身缩进来数矩阵条目：缩进或写法一变断言就失真"
    );

    let jobs = workflow_jobs(&workflow);
    let package = jobs
        .iter()
        .find(|(name, _)| name == "package")
        .expect("release.yml 应有 package 作业");
    assert!(
        package
            .1
            .iter()
            .any(|line| line.contains("manifest-${{ matrix.target }}.txt")),
        "package 作业应为每个 target 落一份 manifest-<target>.txt"
    );
    assert!(
        package
            .1
            .iter()
            .any(|line| line.contains("dist/manifest-*.txt")),
        "manifest 必须随 artifact 上传，否则 release 作业一个都收不到"
    );

    let release = jobs
        .iter()
        .find(|(name, _)| name == "release")
        .expect("release.yml 应有 release 作业");
    assert!(
        release.1.iter().any(|line| line.contains("manifest-*.txt")),
        "release 作业应按 dist/manifest-*.txt 核对归档数"
    );
    assert!(
        !release
            .1
            .iter()
            .any(|line| line.contains("../.github/workflows/release.yml")),
        "release 作业不应再读 workflow 自身来数构建目标"
    );
}

/// 锚点计算的单元测试。
///
/// slugify / heading_slugs 是守卫自己的逻辑：它们错了，锚点校验会安静地放过坏链接。
/// 只靠仓库里现有的真实链接间接覆盖不够——改坏重名编号或围栏判断后，
/// 只要那几条链接仍能命中，测试照样全绿。这里直接钉住规则本身。
#[cfg(test)]
mod anchor_unit_tests {
    use super::{heading_slugs, slugify};

    #[test]
    fn slugify_drops_punctuation_and_keeps_cjk() {
        assert_eq!(slugify("10. 文档维护"), "10-文档维护");
        // 全角括号不在 GitHub 的锚点里，必须整段去掉而不是保留。
        assert_eq!(slugify("测试（括号）"), "测试括号");
    }

    #[test]
    fn headings_inside_code_fences_are_not_anchors() {
        let content = "## 真标题\n\n```text\n# 假标题\n```\n\n### 另一个\n";
        let slugs = heading_slugs(content);
        assert!(
            slugs.contains(&"真标题".to_string()),
            "围栏外的标题应算锚点：{slugs:?}"
        );
        assert!(
            !slugs.contains(&"假标题".to_string()),
            "围栏内的 # 是示例代码，不是标题：{slugs:?}"
        );
    }

    #[test]
    fn duplicate_headings_get_numeric_suffixes() {
        let slugs = heading_slugs("## x\n## x\n## x\n");
        assert_eq!(slugs, vec!["x", "x-1", "x-2"]);
    }
}

#[cfg(test)]
mod link_unit_tests {
    use std::path::{Path, PathBuf};

    use super::{markdown_link_targets, resolve_link};

    /// 围栏代码块里的 [x](y) 是示例，不是真实链接。
    #[test]
    fn link_targets_skip_fenced_code_blocks() {
        let content = "见 [a](a.md)\n\n```text\n[b](b.md)\n```\n\n![c](c.png)\n";
        assert_eq!(
            markdown_link_targets(content),
            vec!["a.md".to_string(), "c.png".to_string()],
            "围栏内的链接不应被当成真实链接"
        );
    }

    /// 链接目标两端的空白与尖括号要去掉；空目标不产生条目。
    #[test]
    fn link_targets_trim_angle_brackets_and_whitespace() {
        let content = "[a](<docs/a b.md>) [b]( docs/b.md ) [空]()";
        assert_eq!(
            markdown_link_targets(content),
            vec!["docs/a b.md".to_string(), "docs/b.md".to_string()]
        );
    }

    /// 相对链接按文档所在目录解析，/ 开头按仓库根解析；锚点与外部链接跳过。
    #[test]
    fn relative_and_rooted_links_resolve_against_the_document() {
        let root = Path::new("repo");
        let document = Path::new("repo/docs/a.md");
        assert_eq!(
            resolve_link(root, document, "b.md#section"),
            Some(PathBuf::from("repo/docs/b.md"))
        );
        assert_eq!(
            resolve_link(root, document, "/README.md"),
            Some(PathBuf::from("repo/README.md"))
        );
        assert_eq!(
            resolve_link(root, document, "b.md?plain=1"),
            Some(PathBuf::from("repo/docs/b.md"))
        );
        assert_eq!(resolve_link(root, document, "#anchor"), None);
        assert_eq!(
            resolve_link(root, document, "https://example.com/a.md"),
            None
        );
        assert_eq!(resolve_link(root, document, "mailto:a@b.c"), None);
    }
}

// ── 可推导的计数与设置总表：由代码生成后与文档比对（issue #34）──────────────
//
// 这两组检查回答同一个问题：文档里写的数字 / 表格，改了代码却没改文档会不会红。
// 判定标准是「这个数字能不能从代码算出来」：
//
// - 能算出来的（设置行数、快捷键动作数、内置主题数、页面数、存档份数……）一律
//   从代码推导，文档只保留数字本身，测试负责比对；
// - 算不出来的（60 × 20 终端下限、存档版本号、日志保留 14 / 30 天、FSRS 默认
//   阈值这类本身就是契约的数字）继续写在文档里，改了它们属于行为变更。
//
// 设置项分区总表更严格：整张表的前 6 列由 SETTING_ROWS + SECTIONS +
// SettingState::default() + EditTarget::range() 生成后逐格比对，第 7 列
// 「作用与生效」是说明性散文，不参与比对。

/// 解析一个 Rust 源文件；解析失败直接失败——守卫不能静默跳过。
fn rust_file(path: &Path) -> syn::File {
    let source = fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("读取 {} 失败: {err}", path.display()));
    syn::parse_file(&source).unwrap_or_else(|err| panic!("解析 {} 失败: {err}", path.display()))
}

/// `enum` 的变体数（`Screen` 的 13 个页面就是这么数出来的）。
fn enum_variants(file: &syn::File, name: &str) -> usize {
    file.items
        .iter()
        .find_map(|item| match item {
            syn::Item::Enum(item) if item.ident == name => Some(item.variants.len()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("源码里应有 enum {name}"))
}

/// `struct` 的字段数（`ThemeColors` 的 13 个颜色 token）。
fn struct_fields(file: &syn::File, name: &str) -> usize {
    file.items
        .iter()
        .find_map(|item| match item {
            syn::Item::Struct(item) if item.ident == name => Some(item.fields.len()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("源码里应有 struct {name}"))
}

/// 顶层 `pub fn` 里以 `prefix` 开头的个数（每种弹层一个 `render_*` 入口）。
fn pub_fn_count(file: &syn::File, prefix: &str) -> usize {
    file.items
        .iter()
        .filter(|item| match item {
            syn::Item::Fn(item) => {
                matches!(item.vis, syn::Visibility::Public(_))
                    && item.sig.ident.to_string().starts_with(prefix)
            }
            _ => false,
        })
        .count()
}

/// `SettingState` 的具名字段名（serde 序列化后把 camelCase 还原成 snake_case）。
fn setting_state_keys() -> Vec<String> {
    let value = serde_json::to_value(SettingState::default()).expect("SettingState 应可序列化");
    value
        .as_object()
        .expect("SettingState 应序列化成对象")
        .keys()
        .map(|key| camel_to_snake(key))
        .collect()
}

fn camel_to_snake(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_ascii_uppercase() {
            out.push('_');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// 已知存档份数：`doctor` 列出的清单就是全部存档。
fn save_file_count() -> usize {
    let home = tempfile::tempdir().expect("tempdir");
    FileStore::new(home.path())
        .expect("FileStore")
        .describe_files()
        .len()
}

fn screenshot_count(root: &Path) -> usize {
    fs::read_dir(root.join("docs/screenshots"))
        .expect("docs/screenshots 应存在")
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "png"))
        .count()
}

/// 内置词库的登记值与词条文件字节数（`assets/` 是运行期只读资源）。
///
/// 返回 `word.json` 里每一本的 `(enName, 登记词数, 千分位字节数)`，外加文章书目的篇数。
fn asset_counts(root: &Path) -> (Vec<(String, u64, String)>, u64) {
    let read = |name: &str| -> Vec<serde_json::Value> {
        let text = fs::read_to_string(root.join("assets/list").join(name))
            .unwrap_or_else(|err| panic!("读取 assets/list/{name} 失败: {err}"));
        serde_json::from_str(&text)
            .unwrap_or_else(|err| panic!("解析 assets/list/{name} 失败: {err}"))
    };
    let dicts = read("word.json")
        .into_iter()
        .map(|entry| {
            let en_name = entry["enName"]
                .as_str()
                .unwrap_or_else(|| panic!("word.json 的每条都应有 enName"))
                .to_string();
            let file = entry["url"]
                .as_str()
                .unwrap_or_else(|| panic!("{en_name} 应有 url"));
            let bytes = fs::metadata(root.join("assets/dicts/en/word").join(file))
                .unwrap_or_else(|err| panic!("{en_name} 的词条文件应存在: {err}"))
                .len();
            let length = entry["length"]
                .as_u64()
                .unwrap_or_else(|| panic!("{en_name} 的 length 应是数字"));
            (en_name, length, thousands(bytes))
        })
        .collect::<Vec<_>>();
    let articles = read("article.json")
        .into_iter()
        .find(|entry| entry["enName"] == "nce1")
        .expect("article.json 应登记 nce1")["length"]
        .as_u64()
        .expect("length 应是数字");
    (dicts, articles)
}

/// 4487640 → "4,487,640"（文档里就是这么写的）。
fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[test]
fn documented_counts_match_the_code() {
    let root = repo_root();

    let rows = SETTING_ROWS.len();
    let actions = SETTING_ROWS
        .iter()
        .filter(|(_, kind)| matches!(kind, SettingKind::Action(_)))
        .count();
    let configs = rows - actions;
    let sections = SECTIONS.len();
    // 这两行不是 `SettingState` 配置项：每日词数写词典元数据，高级 FSRS 是入口行。
    for (key, kind) in [
        ("daily_words", SettingKind::Number(EditTarget::PerDay)),
        ("advanced_fsrs", SettingKind::AdvancedFsrs),
    ] {
        assert!(
            SETTING_ROWS.contains(&(key, kind)),
            "{key} 的设置行类型变了，配置项计数（configs - 2）要跟着改"
        );
    }
    let setting_items = configs - 2;
    // 其中「有 UI 且生效」的项：`repeat_custom_count` 只在 `repeat_count == 100`
    // 时参与计算，文档单列成「条件生效」。
    const CONDITIONAL: [&str; 1] = ["repeat_custom_count"];
    for key in CONDITIONAL {
        assert!(
            SETTING_ROWS.iter().any(|(row_key, _)| *row_key == key),
            "条件生效的 {key} 已不在 SETTING_ROWS 里，文档的分类要跟着改"
        );
    }
    let ui_items = setting_items - CONDITIONAL.len();
    let fields = setting_state_keys().len();
    let adv_rows = AdvFsrsRow::ALL.len();
    let weights = AdvFsrsRow::WEIGHT_COUNT;
    let shortcuts = ShortcutAction::ALL.len();
    let themes = builtin_specs().len();
    let tokens = struct_fields(&rust_file(&root.join("src/theme/mod.rs")), "ThemeColors");
    let modes = PRACTICE_MODES.len();
    let flows = BUILTIN_FLOW_MODES.len();
    let saves = save_file_count();
    let screens = enum_variants(&rust_file(&root.join("src/app/mod.rs")), "Screen");
    let overlays = pub_fn_count(&rust_file(&root.join("src/ui/overlays.rs")), "render_");
    let screenshots = screenshot_count(&root);
    let (dicts, articles) = asset_counts(&root);
    let cet4 = dicts
        .iter()
        .find(|(en_name, _, _)| en_name == "cet4")
        .expect("word.json 应登记 cet4");
    let words = cet4.1;
    let bytes = cet4.2.clone();
    // 高级 FSRS 页里「有 UI 且生效」的项：数值 / 开关行（21 个权重按一组、
    // 恢复默认行不算）。
    let adv_items = adv_rows - weights - 1;
    // 分区分布（通用 5 行 → 音频 6 行 → …）同样跟着 SETTING_ROWS 走。
    let generated = generated_setting_rows();
    let section_chain = SECTIONS
        .iter()
        .map(|(_, title)| {
            let count = generated.iter().filter(|row| row.section == *title).count();
            format!("{title}（{count} 行）")
        })
        .collect::<Vec<_>>()
        .join("→ ");
    // FSRS 阈值与发音倍速的散文里也重复了同一组数字。
    let fsrs = SettingState::default();
    let (easy, good, hard) = (
        fsrs.fsrs_easy_limit,
        fsrs.fsrs_good_limit,
        fsrs.fsrs_hard_limit,
    );
    let (speed_min, speed_max) = EditTarget::WordSoundSpeed
        .range()
        .expect("发音倍速应有区间");
    // 仍需手改的两个步进列表：默认值同样是代码里的常量。
    let quote = '"';
    let steps = |list: &[String]| {
        let items: Vec<String> = list
            .iter()
            .map(|step| format!("{quote}{step}{quote}"))
            .collect();
        format!("[{}]", items.join(", "))
    };
    let learning_steps = steps(&fsrs.fsrs_parameters.learning_steps);
    let relearning_steps = steps(&fsrs.fsrs_parameters.relearning_steps);
    let simple = SIMPLE_WORDS.len();
    let group = GROUP_SIZE;
    let recent = RECENT_DAYS;
    let tail = LOG_TAIL_LINES;
    // 另外三本只保留单词 / 音标 / 释义的词库：登记词数在四份文档与 CLAUDE.md 里重复。
    let count_of = |name: &str| -> u64 {
        dicts
            .iter()
            .find(|(en_name, _, _)| en_name == name)
            .unwrap_or_else(|| panic!("word.json 应登记 {name}"))
            .1
    };
    let (cet6, voa, it) = (count_of("cet6"), count_of("voa"), count_of("itVocabulary"));

    let claims: Vec<(&str, String)> = vec![
        // 设置页：行 / 配置项 / 动作项 / 分区
        (
            "docs/settings.md",
            format!("{rows} 行 = {configs} 个配置项 + {actions} 个动作项"),
        ),
        (
            "docs/usage.md",
            format!("{rows} 行（{configs} 个配置项 + {actions} 个动作项）"),
        ),
        (
            "docs/architecture.md",
            format!("{rows} 行（{configs} 配置 + {actions} 动作）"),
        ),
        ("docs/README.md", format!("设置页 {rows} 行")),
        ("README.md", format!("设置页 {rows} 行")),
        (
            "docs/upstream-parity.md",
            format!("{sections} 分区 {rows} 行"),
        ),
        (
            "docs/upstream-parity.md",
            format!("设置页 {rows} 行 = {sections} 个分区"),
        ),
        // 设置页覆盖的配置项与「有 UI 且生效」的项
        ("docs/settings.md", format!("{setting_items} 个配置项")),
        (
            "docs/upstream-parity.md",
            format!("{setting_items} 个 `SettingState` 配置项"),
        ),
        ("docs/settings.md", format!("有 UI 且生效（{ui_items} 项）")),
        (
            "docs/settings.md",
            format!("（设置页 {ui_items} 项 + 高级 FSRS 页 {adv_items} 项）"),
        ),
        // 分区分布与设置页总数是同一份 SETTING_ROWS
        ("docs/settings.md", section_chain),
        // 散文里重复的 FSRS 阈值与发音倍速
        ("docs/settings.md", format!("默认 {easy} / {good} / {hard}")),
        ("docs/settings.md", format!("默认 {}~{} 次", easy + 1, good)),
        ("docs/settings.md", format!("默认 {}~{} 次", good + 1, hard)),
        ("docs/settings.md", format!("{} 次及以上", hard + 1)),
        (
            "docs/settings.md",
            format!("设置页可调 {speed_min} ~ {speed_max}"),
        ),
        (
            "docs/settings.md",
            format!("| `learning_steps` | `{learning_steps}` |"),
        ),
        (
            "docs/settings.md",
            format!("| `relearning_steps` | `{relearning_steps}` |"),
        ),
        // SettingState 具名字段
        ("docs/settings.md", format!("{fields} 个具名字段")),
        ("docs/persistence.md", format!("{fields} 个具名字段")),
        ("docs/architecture.md", format!("{fields} 个具名字段")),
        ("docs/upstream-parity.md", format!("{fields} 个具名字段")),
        ("docs/upstream-parity.md", format!("{fields} 个字段")),
        ("CLAUDE.md", format!("{fields} 个具名字段")),
        // 高级 FSRS 页与权重
        ("docs/settings.md", format!("共 **{adv_rows} 行**")),
        ("docs/usage.md", format!("一张 {adv_rows} 行的单列表格")),
        ("docs/settings.md", format!("{weights} 个权重")),
        ("docs/usage.md", format!("{weights} 个权重")),
        ("docs/upstream-parity.md", format!("{weights} 个权重")),
        ("README.md", format!("{weights} 个权重")),
        // 快捷键动作
        ("docs/shortcuts.md", format!("{shortcuts} 个动作")),
        ("docs/usage.md", format!("**{shortcuts} 个动作**")),
        ("docs/README.md", format!("{shortcuts} 个动作")),
        ("README.md", format!("{shortcuts} 个动作")),
        (
            "docs/architecture.md",
            format!("ShortcutAction {shortcuts} 个"),
        ),
        // 内置主题与颜色 token
        ("docs/themes.md", format!("内置 {themes} 套主题")),
        ("docs/architecture.md", format!("{themes} 套内置主题")),
        ("docs/README.md", format!("{themes} 套内置")),
        ("README.md", format!("{themes} 套内置")),
        ("docs/themes.md", format!("{tokens} 个颜色 token")),
        ("docs/architecture.md", format!("{tokens} 个颜色 token")),
        ("README.md", format!("{tokens} 个颜色 token")),
        ("docs/README.md", format!("{tokens} token")),
        ("docs/development.md", format!("{tokens} 个 token")),
        // 练习模式与内置流程
        ("docs/architecture.md", format!("{modes} 种练习模式")),
        ("README.md", format!("{modes} 种练习模式")),
        ("docs/usage.md", format!("### {modes} 种练习模式")),
        ("docs/README.md", format!("{modes} 种练习模式")),
        ("docs/settings.md", format!("练习模式 {modes} 种")),
        ("docs/architecture.md", format!("{flows} 个内置练习流程")),
        ("docs/usage.md", format!("{flows} 个内置流程")),
        ("README.md", format!("{flows} 个模式有内置流程")),
        ("docs/upstream-parity.md", format!("{flows} 个内置流程")),
        ("docs/README.md", format!("TUI 有 {flows} 个内置流程")),
        // 简单词表与跟写分组
        (
            "docs/settings.md",
            format!("SIMPLE_WORDS` 的 {simple} 个常见词"),
        ),
        ("docs/persistence.md", format!("默认 {simple} 个")),
        ("docs/usage.md", format!("{group} 词小组")),
        ("docs/upstream-parity.md", format!("{group} 词小组")),
        // 统计窗口与崩溃报告附带的日志行数
        ("docs/usage.md", format!("最近 {recent} 个有记录的自然日")),
        ("docs/usage.md", format!("最近 {tail} 行日志")),
        ("docs/development.md", format!("最近 {tail} 行日志")),
        ("docs/persistence.md", format!("最近 {tail} 行日志")),
        // 存档份数
        ("docs/persistence.md", format!("{saves} 份存档")),
        ("docs/architecture.md", format!("{saves} 份存档")),
        ("docs/development.md", format!("{saves} 份存档")),
        ("docs/README.md", format!("{saves} 份存档")),
        ("README.md", format!("{saves} 份存档")),
        // 页面与弹层
        ("README.md", format!("{screens} 个页面")),
        ("docs/usage.md", format!("共 {screens} 个页面")),
        ("docs/architecture.md", format!("{screens} 个屏幕")),
        ("README.md", format!("{overlays} 种弹层")),
        ("docs/usage.md", format!("{overlays} 种弹层")),
        ("docs/architecture.md", format!("{overlays} 种弹层")),
        ("CLAUDE.md", format!("{overlays} 种弹层")),
        // 截图与内置资源
        ("docs/development.md", format!("{screenshots} 张图")),
        ("docs/development.md", format!("{words} 词，{bytes} 字节")),
        ("docs/architecture.md", format!("CET4_T.json（{words} 词）")),
        ("docs/architecture.md", format!("CET-4（{words} 词）")),
        (
            "docs/development.md",
            format!("《新概念英语1》（{articles} 篇）"),
        ),
        ("CLAUDE.md", format!("{words} 词")),
        // 另外三本内置词库：词数与登记行在四份文档里重复
        ("docs/architecture.md", format!("CET6_T.json（{cet6} 词）")),
        ("docs/architecture.md", format!("voa.json（{voa} 词）")),
        (
            "docs/architecture.md",
            format!("itVocabulary.json（{it} 词）"),
        ),
        ("CLAUDE.md", format!("CET-6 {cet6} 词")),
        ("docs/development.md", format!("CET-6（{cet6} 词）")),
        ("docs/development.md", format!("VOA 基础词库（{voa} 词）")),
        ("docs/development.md", format!("计算机专用英语（{it} 词）")),
        ("docs/upstream-parity.md", format!("CET-6（{cet6} 词）")),
        (
            "docs/upstream-parity.md",
            format!("VOA 基础词库（{voa} 词）"),
        ),
        (
            "docs/upstream-parity.md",
            format!("计算机专用英语（{it} 词）"),
        ),
        (
            "docs/persistence.md",
            format!("`2` / `cet6` / `CET6_T.json` / {cet6}"),
        ),
        (
            "docs/persistence.md",
            format!("`131` / `voa` / `voa.json` / {voa}"),
        ),
        (
            "docs/persistence.md",
            format!("`250` / `itVocabulary` / `itVocabulary.json` / {it}"),
        ),
    ];

    let mut missing = Vec::new();
    for (document, needle) in claims {
        let content = fs::read_to_string(root.join(document))
            .unwrap_or_else(|err| panic!("读取 {document} 失败: {err}"));
        if !content.contains(&needle) {
            missing.push(format!("{document}: 找不到「{needle}」"));
        }
    }
    assert!(
        missing.is_empty(),
        "以下可推导的计数与代码不一致（改了代码就要同步改文档）：\n{}",
        missing.join("\n")
    );
}

/// 设置行 key → `SettingState` 字段名；`None` 表示这一行不是 `SettingState` 字段
/// （每日词数写 `dict.json` 的词典元数据，高级 FSRS 与两个动作行是入口 / 动作）。
fn state_field(row_key: &str) -> Option<&'static str> {
    Some(match row_key {
        "word_practice_mode" => "word_practice_mode",
        "theme" => "theme",
        "sound_type" => "sound_type",
        "big_word" => "tui_big_word",
        "shortcut_settings" => "shortcut_key_map",
        "keyboard_sound" => "keyboard_sound",
        "effect_sound" => "effect_sound",
        "word_sound" => "word_sound",
        "article_sound" => "article_sound",
        "tts_source" => "tts_source",
        "word_sound_speed" => "word_sound_speed",
        "word_review_ratio" => "word_review_ratio",
        "auto_random_review" => "auto_add_random_review_when_no_due",
        "ignore_simple_word" => "ignore_simple_word",
        "auto_next_word" => "auto_next_word",
        "repeat_count" => "repeat_count",
        "repeat_custom_count" => "repeat_custom_count",
        "wait_time" => "wait_time_for_change_word",
        "space_cooldown" => "space_cooldown_time",
        "input_wrong_clear" => "input_wrong_clear",
        "ignore_case" => "ignore_case",
        "show_word_question" => "show_word_question",
        "show_etymology" => "show_etymology_and_rel_words",
        "show_near_word" => "show_near_word",
        "show_usage_tips" => "show_usage_tips",
        "fsrs_easy_limit" => "fsrs_easy_limit",
        "fsrs_good_limit" => "fsrs_good_limit",
        "fsrs_hard_limit" => "fsrs_hard_limit",
        "request_retention" => "fsrsParameters.request_retention",
        "reset_practice_progress" | "clear_all_data" | "daily_words" | "advanced_fsrs" => {
            return None;
        }
        other => panic!("新增设置行 {other} 时要在 state_field 里补上对应字段"),
    })
}

/// 文档「配置键」列。
fn config_key_cell(row_key: &str) -> String {
    match row_key {
        "daily_words" => "词典元数据 `perDayStudyNumber`".to_string(),
        "advanced_fsrs" => "`advanced_fsrs`（入口）".to_string(),
        other => format!("`{}`", state_field(other).unwrap_or(other)),
    }
}

/// 文档「类型」列。
fn type_text(kind: SettingKind) -> &'static str {
    match kind {
        SettingKind::Mode
        | SettingKind::Theme
        | SettingKind::SoundType
        | SettingKind::AudioSource => "枚举",
        SettingKind::Bool => "布尔",
        SettingKind::Number(EditTarget::WordSoundSpeed) => "浮点倍率",
        SettingKind::Number(EditTarget::Retention) => "整数 %",
        SettingKind::Number(_) => "整数",
        SettingKind::Shortcuts | SettingKind::AdvancedFsrs => "入口",
        SettingKind::Action(_) => "动作",
    }
}

fn bool_text(value: bool) -> &'static str {
    if value { "开启" } else { "关闭" }
}

/// 文档「默认值」列：全部取自 `SettingState::default()`（每日词数取词典默认）。
fn default_text(key: &str, kind: SettingKind, defaults: &SettingState) -> String {
    match kind {
        SettingKind::Mode => practice_mode_name(defaults.word_practice_mode).to_string(),
        SettingKind::Theme => ThemeRegistry::builtin().label(&defaults.theme),
        SettingKind::SoundType => {
            if defaults.sound_type == "uk" {
                "英式 (uk)".to_string()
            } else {
                "美式 (us)".to_string()
            }
        }
        SettingKind::Bool => {
            let field = BoolSetting::from_key(key)
                .unwrap_or_else(|| panic!("布尔设置行 {key} 缺 BoolSetting 映射"));
            bool_text(field.get(defaults)).to_string()
        }
        SettingKind::Number(target) => match target {
            EditTarget::PerDay => DEFAULT_PER_DAY.to_string(),
            EditTarget::Ratio => defaults.word_review_ratio.to_string(),
            EditTarget::Repeat => defaults.repeat_count.to_string(),
            EditTarget::RepeatCustom => match defaults.repeat_custom_count {
                Some(value) => value.to_string(),
                None => "空（UI 显示 1）".to_string(),
            },
            EditTarget::WaitMs => defaults.wait_time_for_change_word.to_string(),
            EditTarget::SpaceCooldown => defaults.space_cooldown_time.to_string(),
            EditTarget::EasyLimit => defaults.fsrs_easy_limit.to_string(),
            EditTarget::GoodLimit => defaults.fsrs_good_limit.to_string(),
            EditTarget::HardLimit => defaults.fsrs_hard_limit.to_string(),
            EditTarget::Retention => {
                format!(
                    "{}",
                    (defaults.fsrs_parameters.request_retention * 100.0).round()
                )
            }
            EditTarget::WordSoundSpeed => format!("{:.1}", defaults.word_sound_speed),
            EditTarget::MaximumInterval => {
                format!("{}", defaults.fsrs_parameters.maximum_interval.round())
            }
            EditTarget::Note | EditTarget::DictName | EditTarget::Weight(_) => "—".to_string(),
        },
        SettingKind::AudioSource => {
            if defaults.tts_source == "youdao" {
                "有道发音（需网络）".to_string()
            } else {
                "系统 TTS".to_string()
            }
        }
        SettingKind::Shortcuts | SettingKind::AdvancedFsrs | SettingKind::Action(_) => {
            "—".to_string()
        }
    }
}

/// 文档「可选值 / 范围」列：数字行的区间来自 `EditTarget::range()`。
fn range_text(kind: SettingKind) -> String {
    match kind {
        SettingKind::Mode => format!("{} 种模式（见下）", PRACTICE_MODES.len()),
        SettingKind::Theme => {
            let names: Vec<String> = builtin_specs()
                .iter()
                .map(|spec| spec.name.clone())
                .collect();
            format!("自动 / {} / 自定义", names.join(" / "))
        }
        SettingKind::SoundType => "美式 / 英式".to_string(),
        SettingKind::Bool => "开启 / 关闭".to_string(),
        SettingKind::AudioSource => "系统 TTS / 有道发音".to_string(),
        SettingKind::Number(EditTarget::PerDay) => "1 ~ 当前词库词数".to_string(),
        SettingKind::Number(EditTarget::WordSoundSpeed) => {
            let (min, max) = EditTarget::WordSoundSpeed
                .range()
                .expect("发音倍速应有区间");
            format!("{:.1} ~ {:.1}", min as f64 / 100.0, max as f64 / 100.0)
        }
        SettingKind::Number(target) => match target.range() {
            Some((min, max)) => format!("{min} ~ {max}"),
            None => "—".to_string(),
        },
        SettingKind::Shortcuts | SettingKind::AdvancedFsrs | SettingKind::Action(_) => {
            "—".to_string()
        }
    }
}

/// 生成的一行：`docs/settings.md` 分区总表的前 6 列。
struct SettingDocRow {
    section: &'static str,
    config_key: String,
    label: String,
    kind: &'static str,
    default: String,
    range: String,
}

/// 分区起点：`SECTIONS` 里的 key 必须真的在 `SETTING_ROWS` 里，否则这里直接失败。
fn section_starts() -> Vec<(&'static str, usize)> {
    SECTIONS
        .iter()
        .map(|(key, title)| {
            let index = SETTING_ROWS
                .iter()
                .position(|(row_key, _)| row_key == key)
                .unwrap_or_else(|| panic!("分区起点 {key} 不在 SETTING_ROWS 里"));
            (*title, index)
        })
        .collect()
}

fn generated_setting_rows() -> Vec<SettingDocRow> {
    let defaults = SettingState::default();
    let starts = section_starts();
    SETTING_ROWS
        .iter()
        .copied()
        .enumerate()
        .map(|(index, (key, kind))| {
            let section = starts
                .iter()
                .rev()
                .find(|(_, start)| *start <= index)
                .map(|(title, _)| *title)
                .unwrap_or("");
            SettingDocRow {
                section,
                config_key: config_key_cell(key),
                label: tr(key),
                kind: type_text(kind),
                default: default_text(key, kind, &defaults),
                range: range_text(kind),
            }
        })
        .collect()
}

/// 从 `docs/settings.md` 的「分区总表」里取出每一行的单元格。
fn documented_setting_rows(content: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut in_table = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("| 分区 |") {
            in_table = true;
            continue;
        }
        if !in_table {
            continue;
        }
        if !trimmed.starts_with('|') {
            break;
        }
        let cells: Vec<String> = trimmed
            .trim_matches('|')
            .split('|')
            .map(|cell| cell.trim().to_string())
            .collect();
        // 表头下的分隔行 `| --- | --- |`。
        if cells
            .iter()
            .all(|cell| !cell.is_empty() && cell.chars().all(|ch| ch == '-'))
        {
            continue;
        }
        rows.push(cells);
    }
    rows
}

/// `docs/settings.md` 的分区总表必须与代码生成的结果逐格一致：手改文档会被拒绝。
#[test]
fn settings_table_matches_the_code() {
    let root = repo_root();
    let content =
        fs::read_to_string(root.join("docs/settings.md")).expect("docs/settings.md 应存在");
    let documented = documented_setting_rows(&content);
    let generated = generated_setting_rows();

    assert_eq!(
        documented.len(),
        generated.len(),
        "docs/settings.md 分区总表应有 {} 行（与 SETTING_ROWS 一致），实际 {} 行",
        generated.len(),
        documented.len()
    );

    let mut mismatches = Vec::new();
    for (index, (doc, code)) in documented.iter().zip(&generated).enumerate() {
        let expected = [
            (code.section.to_string(), "分区"),
            (code.config_key.clone(), "配置键"),
            (code.label.clone(), "界面名称"),
            (code.kind.to_string(), "类型"),
            (code.default.clone(), "默认值"),
            (code.range.clone(), "可选值 / 范围"),
        ];
        if doc.len() != expected.len() + 1 {
            mismatches.push(format!(
                "第 {} 行（{}）有 {} 列，表格应有 {} 列（前 6 列参与比对）",
                index + 1,
                code.config_key,
                doc.len(),
                expected.len() + 1
            ));
            continue;
        }
        for (column, (want, name)) in expected.iter().enumerate() {
            if &doc[column] != want {
                mismatches.push(format!(
                    "第 {} 行（{}）的「{}」列：文档是「{}」，代码是「{}」",
                    index + 1,
                    code.config_key,
                    name,
                    doc[column],
                    want
                ));
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "docs/settings.md 的分区总表与代码不一致（表格由 SETTING_ROWS / SettingState::default / EditTarget::range 生成，改代码后要同步改文档）：\n{}",
        mismatches.join("\n")
    );
}

/// 表格里的配置键必须真的存在于模型里：`state_field` 拼错时这里会红，
/// 而不是把错名字安静地写进文档。
#[test]
fn settings_table_config_keys_exist_in_the_model() {
    let keys = setting_state_keys();
    let fsrs_keys: Vec<String> = {
        let value = serde_json::to_value(FsrsParameters::default()).expect("应可序列化");
        value
            .as_object()
            .expect("应序列化成对象")
            .keys()
            .cloned()
            .collect()
    };

    let mut missing = Vec::new();
    for (row_key, _) in SETTING_ROWS {
        let Some(field) = state_field(row_key) else {
            continue;
        };
        if let Some(nested) = field.strip_prefix("fsrsParameters.") {
            if !keys.iter().any(|key| key == "fsrs_parameters")
                || !fsrs_keys.iter().any(|key| key == nested)
            {
                missing.push(format!("{row_key} -> {field}"));
            }
        } else if !keys.iter().any(|key| key == field) {
            missing.push(format!("{row_key} -> {field}"));
        }
    }
    assert!(
        missing.is_empty(),
        "以下设置行指向了不存在的 SettingState 字段：\n{}",
        missing.join("\n")
    );
}

/// 高级 FSRS 子页两张表格里的行（「行 / 默认值 / 范围」列），全部由代码生成。
///
/// 默认值来自 `FsrsParameters::default()` 与 `default_w()`，区间来自
/// `EditTarget::range()` 与 `fsrs::weight_bounds`——与调度器实际夹取的是同一份。
fn generated_adv_fsrs_rows() -> Vec<String> {
    let defaults = FsrsParameters::default();
    let mut rows = Vec::new();

    let (retention_min, retention_max) = EditTarget::Retention.range().expect("留存率应有区间");
    rows.push(format!(
        "| {} | {}%（文件内 `{}`） | {retention_min} ~ {retention_max}（%） |",
        tr("request_retention"),
        (defaults.request_retention * 100.0).round() as i64,
        weight_text(defaults.request_retention),
    ));
    let (interval_min, interval_max) = EditTarget::MaximumInterval
        .range()
        .expect("最大间隔应有区间");
    rows.push(format!(
        "| {} | {} | {interval_min} ~ {interval_max} |",
        tr("maximum_interval"),
        defaults.maximum_interval.round() as i64,
    ));
    rows.push(format!(
        "| {} | {} | 开启 / 关闭 |",
        tr("enable_fuzz"),
        bool_text(defaults.enable_fuzz),
    ));
    rows.push(format!(
        "| {} | {} | 开启 / 关闭 |",
        tr("enable_short_term"),
        bool_text(defaults.enable_short_term),
    ));

    let weights = default_w();
    assert_eq!(
        weights.len(),
        AdvFsrsRow::WEIGHT_COUNT,
        "默认权重个数应与高级 FSRS 页的权重行数一致"
    );
    for (index, default_value) in weights.iter().enumerate() {
        let (min, max) = weight_bounds(&defaults, index);
        // 区间尾注是散文：w[17] / w[18] 的上限随重学步数收紧，w[19] 的下限随
        // 短期调度开关放宽，数字部分仍由 weight_bounds 生成。
        let suffix = match index {
            17 => "（重学步数多于一步时上限更小）",
            18 => "（同上）",
            19 => "（关闭短期调度时下限为 0）",
            _ => "",
        };
        rows.push(format!(
            "| `w[{index}]` | {} | {} | {} ~ {}{suffix} |",
            weight_label(index),
            weight_text(*default_value),
            weight_text(min),
            weight_text(max),
        ));
    }
    rows
}

/// `docs/settings.md` 高级 FSRS 子页的默认值与合法区间必须与代码一致。
#[test]
fn advanced_fsrs_tables_match_the_code() {
    let root = repo_root();
    let content =
        fs::read_to_string(root.join("docs/settings.md")).expect("docs/settings.md 应存在");
    let rows = generated_adv_fsrs_rows();
    assert_eq!(
        rows.len(),
        4 + AdvFsrsRow::WEIGHT_COUNT,
        "高级 FSRS 子页应有 4 个数值 / 开关行 + {} 个权重行",
        AdvFsrsRow::WEIGHT_COUNT
    );

    let missing: Vec<&String> = rows
        .iter()
        .filter(|row| !content.contains(row.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "docs/settings.md 的高级 FSRS 表格与代码不一致（默认值来自 FsrsParameters::default / default_w，区间来自 EditTarget::range / fsrs::weight_bounds）：\n{}",
        missing
            .iter()
            .map(|row| row.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    );
}
