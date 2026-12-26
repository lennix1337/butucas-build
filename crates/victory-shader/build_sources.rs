//! Shared by both translator fingerprint build scripts. What a fingerprint
//! takes of a Rust file is its tokens: no comments, white space,
//! documentation or items only a test build has ([`tokens`]). Of
//! `Cargo.lock` it takes the packages the crate links ([`linked`]). A file is
//! not test-only because its name says so: it is one the module tree reaches
//! in a test build and in no other ([`test_only`]).

use std::{collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}};

use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};
use quote::ToTokens;
use syn::visit_mut::{self, VisitMut};

pub fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("translator source directory") {
        let entry = entry.expect("translator source entry");
        let path = entry.path();
        let ty = entry.file_type().expect("translator source file type");
        assert!(!ty.is_symlink(), "ambiguous translator source: {}", path.display());
        if ty.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

pub fn name(src: &Path, path: &Path) -> String {
    path.strip_prefix(src).expect("source under its root")
        .to_str().expect("UTF-8 source name").replace('\\', "/")
}

/// The tokens of a Rust file as a build that is not a test sees them: what
/// `#[cfg(test)]`, `#[cfg(all(test, windows))]` and `#[test]` mark as whole
/// items is left out (any other condition stays), and so are comments and
/// documentation. A file that does not parse is an error: rustc would refuse
/// it too.
pub fn tokens(source: &str) -> TokenStream {
    let mut file = syn::parse_file(source).expect("translator source parses");
    Strip.visit_file_mut(&mut file);
    file.into_token_stream()
}

/// Whether an item with these attributes exists only in a test build.
fn test_item(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        if a.path().is_ident("test") {
            return true;
        }
        let syn::Meta::List(list) = &a.meta else { return false };
        let condition: String = list.tokens.to_string().split_whitespace().collect();
        a.path().is_ident("cfg") && ["test", "all(test,windows)", "all(windows,test)"].contains(&condition.as_str())
    })
}

/// The attributes of an item; none for the kinds that are kept whatever they say.
fn attributes(item: &syn::Item) -> &[syn::Attribute] {
    use syn::Item;
    match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Macro(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

struct Strip;

impl VisitMut for Strip {
    fn visit_file_mut(&mut self, file: &mut syn::File) {
        file.items.retain(|i| !test_item(attributes(i)));
        visit_mut::visit_file_mut(self, file);
    }

    fn visit_item_mod_mut(&mut self, module: &mut syn::ItemMod) {
        if let Some((_, items)) = &mut module.content {
            items.retain(|i| !test_item(attributes(i)));
        }
        visit_mut::visit_item_mod_mut(self, module);
    }

    fn visit_item_impl_mut(&mut self, block: &mut syn::ItemImpl) {
        block.items.retain(|i| match i {
            syn::ImplItem::Fn(f) => !test_item(&f.attrs),
            syn::ImplItem::Const(c) => !test_item(&c.attrs),
            _ => true,
        });
        visit_mut::visit_item_impl_mut(self, block);
    }

    fn visit_block_mut(&mut self, block: &mut syn::Block) {
        block.stmts.retain(|s| !matches!(s, syn::Stmt::Item(i) if test_item(attributes(i))));
        visit_mut::visit_block_mut(self, block);
    }
}

/// `stream` as bytes: every token with its kind and length, so that no two
/// streams give the same ones. Documentation (`#[doc = ..]`, which is what a
/// doc comment is to the compiler) is left out.
pub fn feed(stream: TokenStream, out: &mut Vec<u8>) {
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    let mut at = 0;
    while at < tokens.len() {
        if let Some(end) = documentation(&tokens, at) {
            at = end;
            continue;
        }
        let mut word = |kind: u8, text: &str| {
            out.push(kind);
            out.extend_from_slice(&(text.len() as u32).to_le_bytes());
            out.extend_from_slice(text.as_bytes());
        };
        match &tokens[at] {
            TokenTree::Ident(i) => word(b'i', &i.to_string()),
            TokenTree::Literal(l) => word(b'l', &l.to_string()),
            TokenTree::Punct(p) => {
                word(if p.spacing() == Spacing::Joint { b'j' } else { b'p' }, &p.as_char().to_string());
            }
            TokenTree::Group(g) => {
                out.push(match g.delimiter() {
                    Delimiter::Parenthesis => b'(',
                    Delimiter::Brace => b'{',
                    Delimiter::Bracket => b'[',
                    Delimiter::None => b'_',
                });
                feed(g.stream(), out);
                out.push(b')');
            }
        }
        at += 1;
    }
}

/// Where the `#[doc ..]` or `#![doc ..]` that starts at `at` ends, if one does.
fn documentation(tokens: &[TokenTree], at: usize) -> Option<usize> {
    let punct = |i: usize, c: char| matches!(tokens.get(i), Some(TokenTree::Punct(p)) if p.as_char() == c);
    if !punct(at, '#') {
        return None;
    }
    let group = at + 1 + usize::from(punct(at + 1, '!'));
    let Some(TokenTree::Group(g)) = tokens.get(group) else { return None };
    let mut inside = g.stream().into_iter();
    let doc = g.delimiter() == Delimiter::Bracket
        && matches!(inside.next(), Some(TokenTree::Ident(i)) if i == "doc")
        && matches!(inside.next(), Some(TokenTree::Punct(p)) if p.as_char() == '=');
    doc.then_some(group + 1)
}

/// The words of `stream`, groups opened.
fn words(stream: TokenStream, out: &mut Vec<String>) {
    for token in stream {
        match token {
            TokenTree::Group(g) => {
                out.push(if g.delimiter() == Delimiter::Brace { "{" } else { "(" }.to_owned());
                words(g.stream(), out);
                out.push(")".to_owned());
            }
            other => out.push(other.to_string()),
        }
    }
}

/// What in `stream` reads something a translation depends on past the door
/// that records it (`asked.rs`), or keeps such a thing where the door does not
/// see it again, or makes the translation depend on where the code stands.
/// Any of these and the shader cache could serve a stale translation.
pub fn outside_the_door(stream: TokenStream) -> Option<String> {
    let mut w = Vec::new();
    words(stream, &mut w);
    let at = |i: usize| w.get(i).map_or("", String::as_str);
    for i in 0..w.len() {
        let path = |names: &[&str]| at(i + 1) == ":" && at(i + 2) == ":" && names.contains(&at(i + 3));
        let found = match at(i) {
            // (a glob or another name would hide the read from these words)
            "env" => path(&["var", "var_os", "vars", "vars_os", "{", "*"]) || at(i + 1) == "as",
            "fs" => path(&["read", "read_to_string", "read_dir", "{", "*"]) || at(i + 1) == "as",
            "File" => path(&["open"]),
            "victory_core" | "OnceLock" | "LazyLock" | "option_env" | "GetEnvironmentVariableW" => true,
            // (a macro, not `line != x`)
            "line" | "column" | "file" | "include" | "include_str" | "include_bytes" => {
                at(i + 1) == "!" && matches!(at(i + 2), "(" | "{")
            }
            _ => false,
        };
        if found {
            return Some(w[i..(i + 4).min(w.len())].join(" "));
        }
    }
    None
}

/// The statics of the translator that are not a `crate::asked::Memo`, by file
/// and name. Each is one of: what the host told the translator and the cache
/// keys on (`host_settings`, `host_nvidia`; for the ray queries, in the answer
/// about the program), a count or a report text no translation is made from,
/// what a caller or a test sets for the span of one call, or the working state
/// of the translation a thread has under way. A new one goes here only if it
/// is one of these: an answer of the door kept anywhere else is asked by the
/// first program alone.
pub const KEPT: &[(&str, &str)] = &[
    ("emit/lower/switches.rs", "HOST_MAX_WAVE"),
    ("emit/lower/switches.rs", "HOST_RDNA"),
    ("emit/lower/switches.rs", "HOST_NVIDIA"),
    ("emit/lower/switches.rs", "ACTIVE_CONFIG"),
    ("emit/lower/switches.rs", "LOWER_MODE"),
    ("emit/lower/switches.rs", "LOWER_DIAG"),
    ("emit/lower/switches.rs", "FUSE_TEST"),
    ("emit/lower/switches.rs", "TEST_LDS_SUB_CAS"),
    ("emit/lower/switches.rs", "LANE_EXIT_APPLIED"),
    ("emit/lower/switches.rs", "COUNTED_APPLIED"),
    ("emit/lower/switches.rs", "SELF_MUL_APPLIED"),
    ("emit/shader.rs", "VIEW_LIMIT"),
    ("emit/shader.rs", "RAW_VIEWS"),
    ("emit/shader.rs", "INDEX_TABLES"),
    ("emit/shader/mesh_compute.rs", "FORM"),
    ("emit/shader/mesh_compute.rs", "MADE"),
    ("emit/sites.rs", "HOST_BINDS"),
    // (thread-local, set by who translates; its answer is recorded: `asked::walks`)
    ("emit/sites.rs", "UNRECOGNISED"),
    ("emit/sites.rs", "FOUND"),
    ("emit/sites.rs", "NEXT"),
    ("emit/sites.rs", "REGISTRY"),
    // (the places of the counters of `VICTORY_LEGACY_MUL_COUNT`: a table written with the set, never cached)
    ("emit/mul_count.rs", "SITES"),
    ("emit/mod.rs", "EARLY_DEPTH_COUNTS"),
    ("emit/mod.rs", "BARRIER_CUT_COUNTS"),
    ("emit/mod.rs", "COMPUTE_IMPLICIT"),
    ("emit/mod.rs", "COMPUTE_IMPLICIT_LANES"),
    ("emit/mod.rs", "LAST_BARRIERS"),
    ("emit/mod.rs", "BARRIERS"),
    ("emit/mod.rs", "SHADER"),
    ("emit/mod.rs", "GRAPHICS_RECOVERY"),
    ("emit/mod.rs", "PACK16_FOR_TESTS"),
    ("emit/bitcode/census.rs", "WRITTEN"),
    ("emit/lower/lds.rs", "WATER_INIT"),
    ("emit/lower/marks.rs", "ON"),
    ("emit/lower/marks.rs", "INCOMPLETE"),
    ("emit/lower/marks.rs", "LAST_WHY"),
    ("emit/lower/marks.rs", "ALL"),
    ("emit/lower/marks.rs", "LAST_ALL"),
    ("emit/title_rules.rs", "CURRENT"),
    ("native/pieces.rs", "HEAP_PAIR"),
    ("patch.rs", "APPLIED"),
    ("resource.rs", "PROVEN"),
    ("resource.rs", "ADDR2_FOR_TESTS"),
    ("structure.rs", "FREE_MEMO"),
    ("structure.rs", "PER_LANE"),
    ("structure.rs", "EXACT_SCC_SPLIT"),
    ("structure.rs", "TEST_SCC_WAVE"),
    ("structure.rs", "NO_MASK_SELECT"),
];

/// The statics `stream` declares (`thread_local!` ones and those written in a
/// macro too), each by name and whether it is a `crate::asked::Memo` with
/// nothing inside that changes after it is made.
pub fn statics(stream: TokenStream) -> Vec<(String, bool)> {
    const MEMO: [&str; 8] = ["crate", ":", ":", "asked", ":", ":", "Memo", "<"];
    let mut w = Vec::new();
    words(stream, &mut w);
    (0..w.len())
        // (`'static` is a lifetime)
        .filter(|&i| w[i] == "static" && (i == 0 || w[i - 1] != "'"))
        .map(|i| {
            let name = w.get(i + 1).cloned().unwrap_or_default();
            let kind: Vec<&str> = w.iter().skip(i + 3).map(String::as_str).take_while(|&t| t != "=").collect();
            let changes = |t: &&str| t.starts_with("Atomic") || ["Mutex", "RwLock", "Cell", "RefCell", "OnceCell", "Once"].contains(t);
            (name, kind.starts_with(&MEMO) && !kind.iter().any(changes))
        })
        .collect()
}

/// A static of the file `file` (its name under `src`) that could keep an
/// answer of the door from the next program: neither a memo nor in [`KEPT`].
pub fn keeps_state(file: &str, stream: TokenStream) -> Option<String> {
    statics(stream)
        .into_iter()
        .find(|(name, memo)| !memo && !KEPT.contains(&(file, name.as_str())))
        .map(|(name, _)| format!("static {name}"))
}

/// The `VICTORY_*` names written in `stream` as a whole string, into `out`:
/// the switches the translator knows. Those only handed to `diag_var` or
/// `diag_set` change what is printed, not what is made, and are left out.
pub fn switches(stream: TokenStream, out: &mut BTreeSet<String>) {
    let mut w = Vec::new();
    words(stream, &mut w);
    for (i, word) in w.iter().enumerate() {
        let Some(name) = word.strip_prefix('"').and_then(|w| w.strip_suffix('"')) else { continue };
        let diag = i >= 2 && w[i - 1] == "(" && w[i - 2].starts_with("diag_");
        if !diag && name.starts_with("VICTORY_") && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
            out.insert(name.to_owned());
        }
    }
}

/// The packages `root` links according to `lock` (a `Cargo.lock`): for each,
/// its name, version, source, checksum and what it depends on. Every listed
/// dependency is followed, so optional and test ones are in too: more than is
/// linked, never less.
pub fn linked(lock: &str, root: &str) -> Vec<String> {
    let lock: toml::Table = lock.parse().expect("Cargo.lock parses");
    let packages = lock.get("package").and_then(toml::Value::as_array).expect("Cargo.lock has packages");
    let field = |p: &toml::Value, key: &str| p.get(key).and_then(toml::Value::as_str).unwrap_or_default().to_owned();
    let needs = |p: &toml::Value| -> Vec<String> {
        p.get("dependencies").and_then(toml::Value::as_array).into_iter().flatten()
            .filter_map(|d| d.as_str().map(str::to_owned)).collect()
    };
    let (mut found, mut queue) = (BTreeSet::new(), vec![root.to_owned()]);
    let mut seen = BTreeSet::new();
    while let Some(wanted) = queue.pop() {
        // "name", "name version" or "name version (source)".
        let mut parts = wanted.split_whitespace();
        let (name, version) = (parts.next().unwrap_or_default(), parts.next());
        for p in packages {
            if field(p, "name") != name || version.is_some_and(|v| field(p, "version") != v) {
                continue;
            }
            let id = format!("{name} {}", field(p, "version"));
            if !seen.insert(id.clone()) {
                continue;
            }
            queue.extend(needs(p));
            found.insert(format!("{id} {} {} {:?}", field(p, "source"), field(p, "checksum"), needs(p)));
        }
    }
    assert!(!found.is_empty(), "{root} is not in Cargo.lock");
    found.into_iter().collect()
}

/// The files under `src` that only a test build compiles: those the module
/// tree from `lib.rs` reaches when nothing is stripped and not when the test
/// items are ([`tokens`]). A file the tree does not reach at all (a module a
/// macro declares) is not among them, and a `#[path]` this cannot read makes
/// the set empty: either way more is fingerprinted, never less.
pub fn test_only(src: &Path, paths: &[PathBuf]) -> BTreeSet<String> {
    let mut sources = BTreeMap::new();
    for p in paths.iter().filter(|p| p.extension().is_some_and(|e| e == "rs")) {
        let s = std::fs::read_to_string(p).expect("UTF-8 translator source");
        sources.insert(name(src, p), s);
    }
    excluded(&sources)
}

fn excluded(sources: &BTreeMap<String, String>) -> BTreeSet<String> {
    match (reached(sources, false), reached(sources, true)) {
        (Some(all), Some(built)) => all.difference(&built).cloned().collect(),
        _ => BTreeSet::new(),
    }
}

/// The files the module tree reaches, `stripped` of test items or not.
fn reached(sources: &BTreeMap<String, String>, stripped: bool) -> Option<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    // Each file with the directory its plain `mod name;` are looked for in.
    let mut queue = vec![("lib.rs".to_owned(), String::new())];
    while let Some((file, children)) = queue.pop() {
        let Some(source) = sources.get(&file) else { continue };
        if !found.insert(file.clone()) {
            continue;
        }
        let mut parsed = syn::parse_file(source).expect("translator source parses");
        if stripped {
            Strip.visit_file_mut(&mut parsed);
        }
        let beside = file.rsplit_once('/').map_or(String::new(), |(d, _)| format!("{d}/"));
        declared(&parsed.items, &beside, &children, false, sources, &mut queue)?;
    }
    Some(found)
}

/// The module files `items` declare. `beside`: the directory of the file they
/// are in; `dir`: where `mod name;` is looked for; `inline`: whether inside a
/// `mod name { .. }` of that file.
fn declared(
    items: &[syn::Item],
    beside: &str,
    dir: &str,
    inline: bool,
    sources: &BTreeMap<String, String>,
    queue: &mut Vec<(String, String)>,
) -> Option<()> {
    for item in items {
        let syn::Item::Mod(module) = item else { continue };
        let name = module.ident.to_string();
        let mut path = None;
        for attr in &module.attrs {
            if attr.path().is_ident("cfg_attr") && attr.meta.to_token_stream().to_string().contains("path") {
                return None;
            }
            if attr.path().is_ident("path") {
                let syn::Meta::NameValue(value) = &attr.meta else { return None };
                let syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(text), .. }) = &value.value else { return None };
                path = Some(text.value());
            }
        }
        if let Some((_, inner)) = &module.content {
            declared(inner, beside, &format!("{dir}{name}/"), true, sources, queue)?;
        } else if let Some(path) = path {
            // (a file named by path looks for its own modules beside itself)
            let file = format!("{}{path}", if inline { dir } else { beside });
            let own = file.rsplit_once('/').map_or(String::new(), |(d, _)| format!("{d}/"));
            queue.push((file, own));
        } else if sources.contains_key(&format!("{dir}{name}.rs")) {
            queue.push((format!("{dir}{name}.rs"), format!("{dir}{name}/")));
        } else {
            queue.push((format!("{dir}{name}/mod.rs"), format!("{dir}{name}/")));
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_only_is_what_a_test_build_alone_reaches() {
        let sources: BTreeMap<String, String> = [
            ("lib.rs", "mod a;\n#[cfg(test)]\nmod t;\n#[cfg(any(test, feature = \"host\"))]\nmod host;\nmod shared;"),
            ("a.rs", "mod b;\n#[cfg(all(test, windows))]\nmod only;\n#[cfg(test)]\n#[path = \"shared.rs\"]\nmod again;\nmod inner { mod c; }"),
            ("a/b.rs", ""),
            ("a/only.rs", "#[path = \"child.rs\"]\nmod child;"),
            ("a/child.rs", ""),
            ("a/inner/c.rs", ""),
            ("t.rs", "mod u;"),
            ("t/u.rs", ""),
            ("host/mod.rs", ""),
            ("shared.rs", ""),
            ("unreached.rs", ""),
        ].into_iter().map(|(p, s)| (p.to_owned(), s.to_owned())).collect();
        let expected: BTreeSet<String> = ["a/child.rs", "a/only.rs", "t.rs", "t/u.rs"].into_iter().map(str::to_owned).collect();
        assert_eq!(excluded(&sources), expected);
    }

    fn hashed(source: &str) -> Vec<u8> {
        let mut out = Vec::new();
        feed(tokens(source), &mut out);
        out
    }

    #[test]
    fn comments_space_documentation_and_tests_change_nothing() {
        let code = "fn f(x: u32) -> u32 { x + 1 }\nstruct S { a: u8 }";
        let same = [
            "// a comment\nfn f(x: u32) -> u32 {\n    x + 1 // another\n}\n/* and */ struct S { a: u8 }",
            "//! the file\n/// the function\nfn f(x: u32) -> u32 { x + 1 }\nstruct S {\n/// a field\na: u8 }",
            "fn f(x: u32) -> u32 { x + 1 }\n#[cfg(test)]\nmod tests { #[test] fn t() {} }\nstruct S { a: u8 }",
            "fn f(x: u32) -> u32 { x + 1 }\n#[cfg(all(test, windows))]\nfn only() {}\nstruct S { a: u8 }\n#[test]\nfn t() {}",
        ];
        for other in same {
            assert_eq!(hashed(other), hashed(code), "{other}");
        }
        let different = [
            "fn f(x: u32) -> u32 { x + 2 }\nstruct S { a: u8 }",
            "fn f(x: u32) -> u32 { x + 1 }\nstruct S { a: u16 }",
            "#[cfg(not(test))]\nfn extra() {}\nfn f(x: u32) -> u32 { x + 1 }\nstruct S { a: u8 }",
            "#[cfg(any(test, feature = \"host\"))]\nfn extra() {}\nfn f(x: u32) -> u32 { x + 1 }\nstruct S { a: u8 }",
            "fn f(x: u32) -> u32 { x + 1 }\nstruct S { a: u8 }\nconst N: &str = \"// not a comment\";",
        ];
        for other in different {
            assert_ne!(hashed(other), hashed(code), "{other}");
        }
        // what stands inside a string is not a comment
        assert_ne!(hashed("const A: &str = \"x // y\";"), hashed("const A: &str = \"x // z\";"));
        assert_ne!(hashed("const A: &str = r#\"/* a */\"#;"), hashed("const A: &str = r#\"/* b */\"#;"));
        assert_ne!(hashed("const A: char = '/'; const B: u8 = 1;"), hashed("const A: char = '/'; const B: u8 = 2;"));
    }

    #[test]
    fn reads_past_the_door_are_found() {
        let found = |s: &str| outside_the_door(tokens(s)).is_some();
        for bad in [
            "fn f() { std::env::var_os(\"A\"); }",
            "use std::env::var; fn f() {}",
            "use std::env::{self, var}; fn f() {}",
            "use std::env as e; fn f() {}",
            "fn f() { victory_core::title::list(\"a\"); }",
            "use std::sync::OnceLock;",
            "fn f() { println!(\"{}\", line!()); }",
            "fn f() { std::fs::read(\"a\"); }",
            "fn f() { m!(std::env::var(\"A\")); }",
            "use std::env::*; fn f() { var(\"A\"); }",
            "use std::fs::*; fn f() { read(\"a\"); }",
            "use std::fs as disk; fn f() {}",
        ] {
            assert!(found(bad), "{bad}");
        }
        for good in [
            "fn f() { crate::asked::is_one(\"A\"); }",
            "const H: &str = env!(\"A\");",
            "#[cfg(test)]\nmod t { fn f() { std::env::var(\"A\"); } }",
            "// std::env::var(\"A\")\nfn f(line: u32, file: u32) -> bool { line != file }",
        ] {
            assert!(!found(good), "{good}");
        }
    }

    #[test]
    fn statics_that_could_keep_an_answer_are_found() {
        let found = |s: &str| keeps_state("x.rs", tokens(s)).is_some();
        for bad in [
            "static A: std::sync::Once = std::sync::Once::new();",
            "fn f() { static A: AtomicU8 = AtomicU8::new(0); }",
            "static A: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);",
            "static mut A: u8 = 0;",
            "thread_local! { static A: Cell<Option<bool>> = const { Cell::new(None) }; }",
            "thread_local!(static A: std::cell::OnceCell<bool> = std::cell::OnceCell::new());",
            "lazy_static! { static ref A: bool = f(); }",
            "macro_rules! m { ($n:ident) => { static $n: bool = false; } }",
            "static A: crate::asked::Memo<std::sync::Mutex<u8>> = crate::asked::Memo::new();",
            "static A: Memo<bool> = Memo::new();",
        ] {
            assert!(found(bad), "{bad}");
        }
        for good in [
            "fn f(a: &'static str) -> &'static [u8] { static ON: crate::asked::Memo<bool> = crate::asked::Memo::new(); g(a) }",
            "#[cfg(test)]\nthread_local! { static A: Cell<bool> = const { Cell::new(false) }; }",
            "const A: &str = \"static\"; // static B: u8",
        ] {
            assert!(!found(good), "{good}");
        }
    }

    /// Every name in [`KEPT`] is a static the tree has: a name left behind would pass a new one.
    #[test]
    fn kept_statics_exist() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for &(file, name) in KEPT {
            let source = std::fs::read_to_string(src.join(file)).expect(file);
            assert!(statics(tokens(&source)).iter().any(|(n, memo)| n == name && !memo), "{file} {name}");
        }
    }

    #[test]
    fn switches_and_linked_packages() {
        let mut out = BTreeSet::new();
        switches(tokens("fn f() { is_one(\"VICTORY_A\"); diag_set(\"VICTORY_B\"); p(\"VICTORY_C is on\"); }"), &mut out);
        assert_eq!(out.into_iter().collect::<Vec<_>>(), ["VICTORY_A"]);
        let lock = "[[package]]\nname = \"root\"\nversion = \"1\"\ndependencies = [\"a\", \"b 2\"]\n\
            [[package]]\nname = \"a\"\nversion = \"1\"\nchecksum = \"x\"\n\
            [[package]]\nname = \"b\"\nversion = \"1\"\n[[package]]\nname = \"b\"\nversion = \"2\"\n\
            [[package]]\nname = \"other\"\nversion = \"1\"\n";
        let got = linked(lock, "root");
        let names: Vec<&str> = got.iter().map(|g| g.split("  ").next().unwrap()).collect();
        assert_eq!(got.len(), 3, "{names:?}");
        assert_eq!(linked(&lock.replace("other", "else"), "root"), got);
        assert_ne!(linked(&lock.replace("\"x\"", "\"y\""), "root"), got);
    }

    #[test]
    fn this_checkout() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut paths = Vec::new();
        files(&src, &mut paths);
        let out = test_only(&src, &paths);
        for file in ["emit/emit_tests.rs", "emit/lds_sub_tests.rs", "emit/lower/tests.rs", "emit/bitcode/opt/vote_gpu_tests.rs"] {
            assert!(out.contains(file), "{file}");
        }
        for file in ["lib.rs", "asked.rs", "emit/mod.rs", "emit/host.rs", "emit/lower/driver.rs"] {
            assert!(!out.contains(file), "{file}");
        }
    }
}
