//! 分层约束：领域层、主题层、底层工具与音频层不能依赖上层模块。
//!
//! `src/domain/` 必须与终端无关，也不能依赖 `app`/`ui`/`store`/`theme`——
//! 这样它才能被单测与 `tw task` 直接复用。早期的自建词典功能让
//! `domain/catalog.rs` 调用了 `store::write_atomic`，形成 `domain ↔ store`
//! 的环；原子写因此挪到更低层的 `src/fs.rs`。
//!
//! 检查用 `syn` 解析源码，而不是手写词法扫描：早期版本把 `'` 当字符字面量
//! 定界符，Rust 的生命周期标注（`&'a str`）会让它把两个 `'` 之间的整段代码
//! 当成字面量丢掉——`domain/typing.rs` 只剩不到 10% 的文本真正被检查。
//!
//! 守卫自身也会被绕过，这几处是 issue #26 补上的：
//!
//! - `super` / `self` 按**文件所在模块的深度**归一，而不是当成字面量 ident。
//!   `src/domain/mod.rs` 里的 `super::app` 是 `crate::app`；`src/theme/load.rs`
//!   里 `mod tests` 内的 `super::super` 是 `crate::theme`（不是 `crate`）。
//! - `include!` 与 `#[path]` 会把扫描目录之外的源码拉进来，而 `syn` 看到的只是
//!   一个字符串字面量 / 一条 `mod` 声明——直接判红，不做内容追踪。
//! - `fs` 与 `audio` 用「只允许白名单」的形式守护：crate 顶层模块取自
//!   `src/lib.rs`、外部 crate 取自 `Cargo.toml`，新增模块 / 依赖会自动进入
//!   禁止清单，不必手工同步（`domain` / `theme` 仍用显式禁止清单，语义是
//!   「只不许这几个上层模块」）。
//!
//! 仍然守不住的：宏在别处定义、在受守护层里展开时，展开结果对 `syn` 不可见；
//! 这需要编译器侧检查，不在本守卫的能力范围内。

use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::Visit;

/// domain 的禁止清单：上层模块与终端相关 crate。
const DOMAIN_FORBIDDEN: &[&str] = &[
    "crate::app",
    "crate::ui",
    "crate::store",
    "crate::theme",
    "ratatui",
    "crossterm",
];

/// theme 只处理“主题是什么”，渲染与状态都在上层。
const THEME_FORBIDDEN: &[&str] = &["crate::app", "crate::ui", "ratatui", "crossterm"];

/// `fs` 是 domain 与 store 的公共底座，成环代价最高：只允许 std + `anyhow`。
///
/// `tempfile` 是 dev-dependency，只在 `#[cfg(test)]` 里用；守卫不区分测试代码。
const FS_ALLOWED_MODULES: &[&str] = &["fs"];
const FS_ALLOWED_CRATES: &[&str] = &["anyhow", "tempfile"];

/// audio 只碰 domain 的设置与 logging，不回头依赖上层。
///
/// 与 `fs` 同理，`tempfile` 只出现在测试里。
const AUDIO_ALLOWED_MODULES: &[&str] = &["audio", "domain", "logging"];
const AUDIO_ALLOWED_CRATES: &[&str] = &["tempfile"];

/// 仓库根：用 `CARGO_MANIFEST_DIR` 定位，不依赖 `cargo test` 的 CWD。
///
/// 旧实现用相对路径 `src/domain`：IDE / `--manifest-path` 下 CWD 不在包根时
/// 会扫到空目录，守卫静默失效（靠 `assert!(!files.is_empty())` 才没变成假绿）。
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// 扫描目标既可以是目录，也可以是单个文件（`src/fs.rs` 是一个文件模块）。
fn source_files(path: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    if path.is_file() {
        out.push(path.to_path_buf());
    } else {
        walk(path, &mut out);
    }
    out.sort();
    out
}

/// 文件所属模块在 crate 下的路径段：`src/domain/flow/mod.rs` → `["domain", "flow"]`。
///
/// `super` / `self` 只有相对这个路径才有意义。`mod.rs` / `lib.rs` / `main.rs`
/// 只表示所在目录本身，不进路径。
fn file_module(path: &Path) -> Vec<String> {
    let relative = path.strip_prefix(repo_root().join("src")).unwrap_or(path);
    let mut segments: Vec<String> = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    if let Some(last) = segments.last_mut() {
        *last = last.trim_end_matches(".rs").to_string();
        if matches!(last.as_str(), "mod" | "lib" | "main") {
            segments.pop();
        }
    }
    segments
}

/// `src/lib.rs` 里的 crate 顶层模块名（`pub mod fs;` → `fs`）。
///
/// 白名单式守卫靠它反推「哪些模块不许用」：新增一个顶层模块，`fs` / `audio`
/// 的禁止清单自动多一条，不会留一个静默的洞。
fn crate_modules() -> Vec<String> {
    let text = std::fs::read_to_string(repo_root().join("src").join("lib.rs")).expect("读 lib.rs");
    let file = syn::parse_file(&text).expect("lib.rs 必须能被 syn 解析");
    let mut modules: Vec<String> = file
        .items
        .iter()
        .filter_map(|item| match item {
            syn::Item::Mod(item_mod) => Some(item_mod.ident.to_string()),
            _ => None,
        })
        .collect();
    assert!(
        modules.iter().any(|module| module == "domain")
            && modules.iter().any(|module| module == "fs"),
        "lib.rs 里没有 mod 声明：分层守卫失效"
    );
    modules.sort();
    modules
}

/// `Cargo.toml` 里声明的全部依赖名（含 dev-dependencies），`-` 归一成 `_`。
///
/// 白名单式守卫靠它反推「哪些外部 crate 不许用」：新增一个依赖，`fs` / `audio`
/// 的禁止清单自动多一条。
fn declared_dependencies() -> Vec<String> {
    let text = std::fs::read_to_string(repo_root().join("Cargo.toml")).expect("读 Cargo.toml");
    let mut names = Vec::new();
    let mut in_dependencies = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_dependencies = matches!(
                line,
                "[dependencies]" | "[dev-dependencies]" | "[build-dependencies]"
            );
            continue;
        }
        // 注释里也可能出现 `=`，且中文说明整体算 `is_alphanumeric`，先剔掉。
        if !in_dependencies || line.starts_with('#') {
            continue;
        }
        let Some((name, _)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        // 依赖项的续行（features 数组里的 `"crossterm",`）不是合法名字，直接跳过。
        if !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '-')
        {
            names.push(name.replace('-', "_"));
        }
    }
    assert!(
        names.iter().any(|name| name == "anyhow"),
        "Cargo.toml 依赖解析失败：分层守卫失效"
    );
    names.sort();
    names.dedup();
    names
}

/// 白名单反推出的禁止清单：crate 里除白名单外的全部顶层模块 + 全部外部 crate。
fn forbidden_outside(allowed_modules: &[&str], allowed_crates: &[&str]) -> Vec<String> {
    let mut forbidden: Vec<String> = crate_modules()
        .into_iter()
        .filter(|module| !allowed_modules.contains(&module.as_str()))
        .map(|module| format!("crate::{module}"))
        .collect();
    forbidden.extend(
        declared_dependencies()
            .into_iter()
            .filter(|name| !allowed_crates.contains(&name.as_str())),
    );
    forbidden.sort();
    forbidden
}

/// 解析源码，返回其中真正引用到的禁止依赖根（如 `crate::store`、`ratatui`）。
///
/// 注释与字符串字面量里的路径会被 `syn` 自然忽略；`use` 分组、全限定路径、
/// `extern crate` 以及宏体里的 `crate::…` 都会被检查到。
/// `module` 是被解析文件所属模块在 crate 下的路径，用来归一 `super` / `self`。
fn forbidden_references(source: &str, forbidden: &[&str], module: &[&str]) -> Vec<String> {
    let file = syn::parse_file(source).expect("源码必须能被 syn 解析");
    let mut visitor = ForbiddenVisitor {
        forbidden,
        module: module
            .iter()
            .map(|segment| (*segment).to_string())
            .collect(),
        found: Vec::new(),
    };
    visitor.visit_file(&file);
    let mut found = visitor.found;
    found.sort();
    found.dedup();
    found
}

struct ForbiddenVisitor<'a> {
    forbidden: &'a [&'a str],
    /// 当前模块在 crate 下的路径；进入内联 `mod` 时压栈、离开时弹栈。
    module: Vec<String>,
    found: Vec<String>,
}

impl ForbiddenVisitor<'_> {
    fn record(&mut self, root: String) {
        if self.forbidden.iter().any(|forbidden| *forbidden == root) {
            self.found.push(root);
        }
    }

    /// 把一段路径归一成依赖根，`crate` / `self` / `super` 都按当前模块展开。
    ///
    /// `super` 超出 crate 根（写了不存在的层级）时夹到根，宁可多报也不漏报。
    fn resolve(&self, segments: &[String]) -> Option<String> {
        let first = segments.first()?.as_str();
        match first {
            "crate" => segments.get(1).map(|second| format!("crate::{second}")),
            "self" => Some(self.resolve_relative(&self.module, &segments[1..])),
            "super" => {
                let levels = segments
                    .iter()
                    .take_while(|segment| segment.as_str() == "super")
                    .count();
                let base = &self.module[..self.module.len().saturating_sub(levels)];
                Some(self.resolve_relative(base, &segments[levels..]))
            }
            other => Some(other.to_string()),
        }
    }

    /// `base` 是已展开的模块路径，`rest` 是它后面剩下的段。
    fn resolve_relative(&self, base: &[String], rest: &[String]) -> String {
        let mut root = if base.is_empty() {
            "crate".to_string()
        } else {
            format!("crate::{}", base.join("::"))
        };
        if let Some(next) = rest.first() {
            root.push_str("::");
            root.push_str(next);
        }
        root
    }

    fn record_use_tree(&mut self, prefix: &mut Vec<String>, tree: &syn::UseTree) {
        match tree {
            syn::UseTree::Path(path) => {
                prefix.push(path.ident.to_string());
                self.record_use_tree(prefix, &path.tree);
                prefix.pop();
            }
            syn::UseTree::Name(name) => {
                prefix.push(name.ident.to_string());
                if let Some(root) = self.resolve(prefix) {
                    self.record(root);
                }
                prefix.pop();
            }
            syn::UseTree::Rename(rename) => {
                prefix.push(rename.ident.to_string());
                if let Some(root) = self.resolve(prefix) {
                    self.record(root);
                }
                prefix.pop();
            }
            syn::UseTree::Glob(_) => {
                if let Some(root) = self.resolve(prefix) {
                    self.record(root);
                }
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.record_use_tree(prefix, item);
                }
            }
        }
    }

    /// 宏体与属性参数都是未解析的 token 流，单独扫一遍 `crate::…` 与外层 crate 名。
    ///
    /// syn 默认的 `visit_token_stream` 是空实现；宏调用（`visit_macro`）和
    /// 属性参数（`visit_meta_list`）最终都会走到这里，因此只需覆写这一处。
    /// token 流里看不到模块层级，`super` / `self` 在这里不做展开。
    fn record_token_stream(&mut self, tokens: TokenStream) {
        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        let mut index = 0;
        while index < trees.len() {
            match &trees[index] {
                TokenTree::Group(group) => self.record_token_stream(group.stream()),
                TokenTree::Ident(ident) if ident == "crate" => {
                    for root in crate_paths_in(&trees[index..]) {
                        self.record(root);
                    }
                }
                TokenTree::Ident(ident) => self.record(ident.to_string()),
                _ => {}
            }
            index += 1;
        }
    }
}

impl<'ast> Visit<'ast> for ForbiddenVisitor<'_> {
    fn visit_path(&mut self, path: &'ast syn::Path) {
        let segments: Vec<String> = path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        if let Some(root) = self.resolve(&segments) {
            self.record(root);
        }
        syn::visit::visit_path(self, path);
    }

    fn visit_use_tree(&mut self, tree: &'ast syn::UseTree) {
        let mut prefix = Vec::new();
        self.record_use_tree(&mut prefix, tree);
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        self.record(item.ident.to_string());
        syn::visit::visit_item_extern_crate(self, item);
    }

    fn visit_token_stream(&mut self, tokens: &'ast TokenStream) {
        self.record_token_stream(tokens.clone());
    }

    /// 内联 `mod` 会改变 `super` 的含义：`src/theme/load.rs` 里的 `mod tests`
    /// 中，`super::super` 是 `crate::theme` 而不是 `crate`。
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let inline = item.content.is_some();
        if inline {
            self.module.push(item.ident.to_string());
        }
        syn::visit::visit_item_mod(self, item);
        if inline {
            self.module.pop();
        }
    }
}

/// 从 `crate` 之后的 token 里取出依赖根，兼容 `crate::store` 与 `crate::{store, ui}`。
fn crate_paths_in(trees: &[TokenTree]) -> Vec<String> {
    let is_colon = |token: Option<&TokenTree>| matches!(token, Some(TokenTree::Punct(punct)) if punct.as_char() == ':');
    if !is_colon(trees.get(1)) || !is_colon(trees.get(2)) {
        return Vec::new();
    }
    match trees.get(3) {
        Some(TokenTree::Ident(ident)) => vec![format!("crate::{ident}")],
        Some(TokenTree::Group(group)) => group_item_roots(group.stream()),
        _ => Vec::new(),
    }
}

/// `crate::{app, store::FileStore, ui}` 里每一项的根。
fn group_item_roots(stream: TokenStream) -> Vec<String> {
    let mut roots = Vec::new();
    let mut at_item_start = true;
    for token in stream {
        match token {
            TokenTree::Punct(punct) if punct.as_char() == ',' => at_item_start = true,
            TokenTree::Ident(ident) if at_item_start => {
                roots.push(format!("crate::{ident}"));
                at_item_start = false;
            }
            _ => at_item_start = false,
        }
    }
    roots
}

/// 绕过守卫的写法：`include!` 与 `#[path]` 拉进来的文件不在扫描范围内。
///
/// 守卫只遍历被守护的目录 / 文件；`#[path = "../app/mod.rs"] mod smuggled;` 与
/// `include!("../app/x.rs")` 的内容对 `syn` 只是一个字符串字面量 / 一条 `mod`
/// 声明，扫不到——所以直接断言它们不存在，而不是假装扫过了。
fn smuggling_constructs(source: &str) -> Vec<String> {
    struct SmuggleVisitor {
        found: Vec<String>,
    }

    impl<'ast> Visit<'ast> for SmuggleVisitor {
        fn visit_macro(&mut self, mac: &'ast syn::Macro) {
            if mac
                .path
                .segments
                .last()
                .is_some_and(|segment| segment.ident == "include")
            {
                self.found.push("include!".to_string());
            }
            syn::visit::visit_macro(self, mac);
        }

        fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
            if attr.path().is_ident("path") {
                self.found.push("#[path]".to_string());
            }
            syn::visit::visit_attribute(self, attr);
        }
    }

    let file = syn::parse_file(source).expect("源码必须能被 syn 解析");
    let mut visitor = SmuggleVisitor { found: Vec::new() };
    visitor.visit_file(&file);
    let mut found = visitor.found;
    found.sort();
    found.dedup();
    found
}

fn assert_layer_is_clean(path: &Path, forbidden: &[&str]) {
    let files = source_files(path);
    assert!(
        !files.is_empty(),
        "{} 下没有找到 .rs 文件：分层守卫失效",
        path.display()
    );
    for file in files {
        let text = std::fs::read_to_string(&file).expect("读源码");
        let smuggled = smuggling_constructs(&text);
        assert!(
            smuggled.is_empty(),
            "{} 里出现了 {}：这类写法会把守卫扫不到的源码拉进来，分层约束看不见它",
            file.display(),
            smuggled.join("、")
        );
        let module = file_module(&file);
        let module: Vec<&str> = module.iter().map(String::as_str).collect();
        let found = forbidden_references(&text, forbidden, &module);
        assert!(
            found.is_empty(),
            "{} 里出现了 {}：这一层不能依赖上层模块或终端 crate",
            file.display(),
            found.join("、")
        );
    }
}

#[test]
fn the_domain_layer_does_not_depend_on_upper_layers() {
    assert_layer_is_clean(&repo_root().join("src").join("domain"), DOMAIN_FORBIDDEN);
}

#[test]
fn the_theme_layer_does_not_depend_on_upper_layers() {
    assert_layer_is_clean(&repo_root().join("src").join("theme"), THEME_FORBIDDEN);
}

/// `fs` 是 domain 与 store 的公共底座：只允许 std + `anyhow`，不许回头调 store。
#[test]
fn the_fs_layer_only_depends_on_std_and_anyhow() {
    let forbidden = forbidden_outside(FS_ALLOWED_MODULES, FS_ALLOWED_CRATES);
    let forbidden: Vec<&str> = forbidden.iter().map(String::as_str).collect();
    assert_layer_is_clean(&repo_root().join("src").join("fs.rs"), &forbidden);
}

/// audio 只碰 domain 的设置与 logging。
#[test]
fn the_audio_layer_only_depends_on_domain_and_logging() {
    let forbidden = forbidden_outside(AUDIO_ALLOWED_MODULES, AUDIO_ALLOWED_CRATES);
    let forbidden: Vec<&str> = forbidden.iter().map(String::as_str).collect();
    assert_layer_is_clean(&repo_root().join("src").join("audio"), &forbidden);
}

/// 守卫自身必须有回归测试：`use crate::store::X;` 要被识别出来。
///
/// 这条用例针对早期版本的真实缺陷——把 `'` 当字符字面量定界符，
/// 于是 `&'static str` 之后的整段代码都被当成字面量丢弃，守卫通过却什么都没查。
#[test]
fn the_layering_guard_detects_a_forbidden_use_statement() {
    let source = r#"
        fn f(x: &'static str) { }
        use crate::store::FileStore;
    "#;
    assert_eq!(
        forbidden_references(source, DOMAIN_FORBIDDEN, &["domain"]),
        ["crate::store"]
    );
}

#[test]
fn the_layering_guard_sees_code_after_lifetimes_and_char_literals() {
    let source = r#"
        fn label<'a>(value: &'a str) -> &'a str {
            let quote = '"';
            let mark = 'x';
            let _ = (quote, mark);
            value
        }

        fn load() {
            let _ = crate::store::FileStore::new();
        }
    "#;
    assert_eq!(
        forbidden_references(source, DOMAIN_FORBIDDEN, &["domain"]),
        ["crate::store"]
    );
}

#[test]
fn the_layering_guard_ignores_comments_and_string_literals() {
    let source = r#"
        // use crate::store::FileStore;
        /* crate::ui::render 只出现在注释里 */
        const HINT: &str = "crate::app::run";
        fn f() {}
    "#;
    assert!(
        forbidden_references(source, DOMAIN_FORBIDDEN, &["domain"]).is_empty(),
        "注释与字符串字面量不算依赖"
    );
}

#[test]
fn the_layering_guard_sees_grouped_imports() {
    let source = "use crate::{app, store::FileStore, ui};";
    assert_eq!(
        forbidden_references(source, DOMAIN_FORBIDDEN, &["domain"]),
        ["crate::app", "crate::store", "crate::ui"]
    );
}

#[test]
fn the_layering_guard_sees_references_inside_macros() {
    let source = "fn f() { assert!(crate::store::FileStore::new().is_ok()); }";
    assert_eq!(
        forbidden_references(source, DOMAIN_FORBIDDEN, &["domain"]),
        ["crate::store"]
    );
}

/// 属性参数也是 token 流：`#[attr(crate::store::X)]` 不能被漏掉。
///
/// syn 默认的 `visit_token_stream` 是空实现，只覆写 `visit_macro` 会漏掉
/// 属性里的路径（旧的手写扫描器反而能抓到）。
#[test]
fn the_layering_guard_sees_references_inside_attribute_tokens() {
    let source = "#[some_attr(crate::store::FileStore)] fn f() {}";
    assert_eq!(
        forbidden_references(source, DOMAIN_FORBIDDEN, &["domain"]),
        ["crate::store"]
    );
}

#[test]
fn the_layering_guard_detects_terminal_crates() {
    assert_eq!(
        forbidden_references("use ratatui::style::Color;", DOMAIN_FORBIDDEN, &["domain"]),
        ["ratatui"]
    );
    assert_eq!(
        forbidden_references(
            "fn f() -> crossterm::Result<()> { todo!() }",
            DOMAIN_FORBIDDEN,
            &["domain"]
        ),
        ["crossterm"]
    );
}

/// `super` 必须按文件所在模块展开：`src/domain/mod.rs` 里的 `super` 就是 crate。
#[test]
fn the_layering_guard_resolves_super_relative_to_the_file_module() {
    assert_eq!(
        forbidden_references("use super::app::Screen;", DOMAIN_FORBIDDEN, &["domain"]),
        ["crate::app"]
    );
    assert_eq!(
        forbidden_references(
            "fn f() -> super::super::store::FileStore { todo!() }",
            DOMAIN_FORBIDDEN,
            &["domain", "flow"]
        ),
        ["crate::store"]
    );
}

/// `self` 指向文件自己的模块，不该被当成「引用了一个叫 self 的 crate」。
#[test]
fn the_layering_guard_resolves_self_to_the_file_module() {
    assert!(
        forbidden_references("use self::app::Screen;", DOMAIN_FORBIDDEN, &["domain"]).is_empty(),
        "crate::domain::app 不是上层模块"
    );
}

/// 内联 `mod` 会再加一层：`src/domain/article.rs` 的 `mod tests` 里
/// `super::super` 是 `crate::domain`，`super::super::super` 才是 crate。
#[test]
fn the_layering_guard_counts_inline_modules_for_super() {
    assert!(
        forbidden_references(
            "mod tests { use super::super::store::FileStore; }",
            DOMAIN_FORBIDDEN,
            &["domain", "article"]
        )
        .is_empty(),
        "crate::domain::store 不是上层模块"
    );
    assert_eq!(
        forbidden_references(
            "mod tests { use super::super::super::store::FileStore; }",
            DOMAIN_FORBIDDEN,
            &["domain", "article"]
        ),
        ["crate::store"]
    );
}

/// 真实文件里的 `super` 不能被误判：`src/theme/load.rs` 的 `mod tests` 里写
/// `super::super::Rgb`，展开是 `crate::theme::Rgb`。
#[test]
fn the_layering_guard_accepts_the_relative_paths_used_in_theme() {
    let source = r#"
        mod tests {
            fn rgb() -> super::super::Rgb { super::super::Rgb::new(0, 0, 0) }
            use super::super::builtin::builtin_specs;
        }
    "#;
    assert!(
        forbidden_references(source, THEME_FORBIDDEN, &["theme", "load"]).is_empty(),
        "crate::theme::* 不是上层模块"
    );
}

#[test]
fn the_layering_guard_rejects_include_and_path_attributes() {
    assert_eq!(
        smuggling_constructs("fn f() { include!(\"../app/x.rs\"); }"),
        ["include!"]
    );
    assert_eq!(
        smuggling_constructs("#[path = \"../app/mod.rs\"] mod smuggled;"),
        ["#[path]"]
    );
    assert!(
        smuggling_constructs("fn f() { let _ = include_str!(\"../app/x.rs\"); }").is_empty(),
        "include_str! 只取字符串，不拉源码"
    );
    assert!(
        smuggling_constructs("mod inner { fn f() {} }").is_empty(),
        "普通的 mod 声明不算绕过"
    );
}

/// 白名单必须真的来自 `Cargo.toml` 与 `src/lib.rs`，否则守卫会静默失效。
#[test]
fn the_layer_allowlists_are_derived_from_the_manifest_and_module_tree() {
    let modules = crate_modules();
    for expected in ["audio", "domain", "fs", "logging", "store", "ui"] {
        assert!(
            modules.iter().any(|module| module == expected),
            "lib.rs 缺 {expected}"
        );
    }
    let dependencies = declared_dependencies();
    for expected in [
        "anyhow",
        "ratatui",
        "serde",
        "serde_json",
        "tempfile",
        "unicode_width",
    ] {
        assert!(
            dependencies.iter().any(|name| name == expected),
            "Cargo.toml 依赖清单缺 {expected}"
        );
    }
}

/// 反推出来的禁止清单要能真的拦住违规：否则「白名单」只是一张空表。
#[test]
fn the_fs_guard_forbids_upper_layers_and_unlisted_crates() {
    let forbidden = forbidden_outside(FS_ALLOWED_MODULES, FS_ALLOWED_CRATES);
    let forbidden: Vec<&str> = forbidden.iter().map(String::as_str).collect();
    assert_eq!(
        forbidden_references(
            "fn f() { crate::store::FileStore::new(); }",
            &forbidden,
            &["fs"]
        ),
        ["crate::store"]
    );
    assert_eq!(
        forbidden_references("use chrono::Utc;", &forbidden, &["fs"]),
        ["chrono"],
        "fs 只允许 std + anyhow"
    );
    assert!(
        forbidden_references("use anyhow::Result;", &forbidden, &["fs"]).is_empty(),
        "anyhow 在允许清单里"
    );
    assert!(
        forbidden_references("use std::path::Path;", &forbidden, &["fs"]).is_empty(),
        "std 永远允许"
    );
}

/// `fs.rs` 是单个文件模块：`source_files` 必须能直接吃文件。
#[test]
fn the_source_scan_accepts_a_single_file() {
    let files = source_files(&repo_root().join("src").join("fs.rs"));
    assert_eq!(files.len(), 1);
    assert!(files[0].ends_with("fs.rs"));
}
