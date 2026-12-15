//! Static test enumeration and changed-symbol extraction with syn.

use std::collections::HashMap;

use proc_macro2::{Delimiter, Span, TokenStream, TokenTree};
use syn::spanned::Spanned;
use syn::{Attribute, ImplItem, Item, TraitItem, Type};

pub struct TestFn {
    pub file: String,
    pub start: u32,
    pub end: u32,
    pub module: String,
    pub name: String,
    pub source: String,
}

/// Module path implied by a file's location inside its package (informational only).
pub fn module_base(rel: &str) -> Vec<String> {
    let parts: Vec<&str> = rel.split('/').collect();
    let rest: &[&str] = match parts.as_slice() {
        ["src", "bin", _] | ["tests", _] => &[],
        ["src", "bin", _, rest @ ..] | ["tests", _, rest @ ..] => rest,
        ["src", rest @ ..] => rest,
        _ => &[],
    };
    let mut out: Vec<String> = rest.iter().map(|s| s.strip_suffix(".rs").unwrap_or(s).to_owned()).collect();
    match out.last().map(String::as_str) {
        Some("mod") => {
            out.pop();
        }
        Some("lib" | "main") if out.len() == 1 => {
            out.pop();
        }
        _ => {}
    }
    out
}

fn line(span: Span) -> u32 {
    span.start().line as u32
}

fn end_line(span: Span) -> u32 {
    span.end().line as u32
}

fn is_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        let segs = &a.path().segments;
        segs.last().is_some_and(|s| s.ident == "test")
            || segs.first().is_some_and(|s| s.ident == "rstest" || s.ident == "test_case")
    })
}

fn ident_name(ident: &syn::Ident) -> String {
    let s = ident.to_string();
    match s.strip_prefix("r#") {
        Some(raw) => raw.to_owned(),
        None => s,
    }
}

/// A `macro_rules!` macro whose expansion defines a `#[test]` fn named by one of its arguments,
/// as ripgrep's `rgtest!(name, |dir, cmd| …)` or globset's `matches!(match9, "*.rs", …)`.
#[derive(Clone, Debug, PartialEq)]
pub struct TestMacro {
    /// The arms that expand to a test, in definition order.
    arms: Vec<Arm>,
    /// The definition's source: shown after each invocation, so the body view sees what the test does.
    pub source: String,
}

/// One `macro_rules!` arm that expands to a test.
#[derive(Clone, Debug, PartialEq)]
struct Arm {
    /// Its matcher, per comma-separated position.
    segs: Vec<Seg>,
    /// Which position is the test's name.
    name: usize,
}

/// A comma-separated part of a matcher.
#[derive(Clone, Debug, PartialEq)]
enum Seg {
    /// `$name:ident`
    Var(String),
    /// A literal identifier, as `not` in `(not, $name:ident, …)`.
    Lit(String),
    /// A repetition `$(…)*`: the arm takes any number of arguments from here on.
    Repeat,
    /// Anything else.
    Other,
}

/// A comma-separated argument of a macro call.
#[derive(Clone, Debug, PartialEq)]
enum Arg {
    /// `$name`, passed on inside a transcriber.
    Var(String),
    Ident(String),
    Other,
}

impl TestMacro {
    /// The first arm an invocation with `args` can match: same count (unless the arm repeats), and
    /// its literal identifiers in place.
    fn arm(&self, args: &[Arg]) -> Option<&Arm> {
        self.arms.iter().find(|a| arm_fits(&a.segs, args))
    }

    /// The name position, for a macro whose arms all agree on one (for tests).
    #[cfg(test)]
    fn arg(&self) -> usize {
        self.arms[0].name
    }
}

fn arm_fits(segs: &[Seg], args: &[Arg]) -> bool {
    let repeats = segs.contains(&Seg::Repeat);
    (args.len() == segs.len() || repeats && args.len() + 1 >= segs.len())
        && segs.iter().zip(args).all(|(s, a)| match s {
            Seg::Lit(l) => matches!(a, Arg::Ident(i) if i == l),
            _ => true,
        })
}

/// Test-generating macros by name.
pub type TestMacros = HashMap<String, TestMacro>;

/// An item-level macro invocation whose macro is not defined earlier in its own file (it may come
/// from another file of the package, as `#[macro_use] mod macros;`). [`resolve`] turns it into a test
/// once the package's macros are known.
pub struct Invocation {
    pub mac: String,
    args: Vec<Arg>,
    module: String,
    start: u32,
    end: u32,
    source: String,
}

/// What [`tests_in`] finds in one file.
#[derive(Default)]
pub struct Scanned {
    pub tests: Vec<TestFn>,
    /// Each module that hosts tests (or invocations that may be tests): its `use` lines and the
    /// signatures of its non-test fns, structs, enums, consts and the like.
    pub contexts: Vec<(String, String)>,
    /// The test-generating macros the file defines, at any depth.
    pub macros: TestMacros,
    /// Item macro invocations left for [`resolve`].
    pub invocations: Vec<Invocation>,
}

/// Every test fn in a parsed file: literal `#[test] fn` items, and invocations of test-generating
/// `macro_rules!` macros defined earlier in the file. `base` is the file's module path.
pub fn tests_in(file: &syn::File, path: &str, base: &[String], src: &str, macros: bool) -> Scanned {
    let lines: Vec<&str> = src.lines().collect();
    let mut walk = Walk { path, lines: &lines, module: base.to_vec(), macros, out: Scanned::default() };
    walk.items(&file.items, &mut TestMacros::new());
    walk.out
}

/// Turns the invocations of a file into tests, with `macros` (the package's test-generating macros).
/// A name already present in the same module (the other arm of a `#[cfg]` pair) is skipped.
pub fn resolve(invocations: Vec<Invocation>, macros: &TestMacros, path: &str, tests: &mut Vec<TestFn>) {
    for inv in invocations {
        if let Some(m) = macros.get(&inv.mac) {
            push_macro_test(tests, path, m, inv);
        }
    }
}

fn push_macro_test(tests: &mut Vec<TestFn>, path: &str, m: &TestMacro, inv: Invocation) {
    let Some(Arg::Ident(name)) = m.arm(&inv.args).and_then(|a| inv.args.get(a.name)) else { return };
    if tests.iter().any(|t| t.module == inv.module && &t.name == name) {
        return;
    }
    tests.push(TestFn {
        file: path.to_owned(),
        start: inv.start,
        end: inv.end,
        module: inv.module,
        name: name.clone(),
        source: format!("{}\n{}", inv.source, m.source),
    });
}

/// Source lines `start..=end` (1-based), each trimmed, joined by a space.
fn snippet(lines: &[&str], start: u32, end: u32) -> String {
    let end = (end as usize).min(lines.len());
    lines.get(start as usize - 1..end).map(|l| l.iter().map(|s| s.trim()).collect::<Vec<_>>().join(" ")).unwrap_or_default()
}

/// Source lines `start..=end` (1-based), as written.
fn verbatim(lines: &[&str], start: u32, end: u32) -> String {
    lines.get(start as usize - 1..(end as usize).min(lines.len())).map(|l| l.join("\n")).unwrap_or_default()
}

struct Walk<'a> {
    path: &'a str,
    lines: &'a [&'a str],
    module: Vec<String>,
    /// Discover tests generated by `macro_rules!` macros (`select.macro_tests`).
    macros: bool,
    out: Scanned,
}

impl Walk<'_> {
    /// `scope` holds the test macros visible here: macro_rules scoping is textual, so a module sees
    /// its parent's definitions made before it, and its own do not leak back out.
    fn items(&mut self, items: &[Item], scope: &mut TestMacros) {
        let mut context: Vec<String> = Vec::new();
        let mut has_tests = false;
        for item in items {
            match item {
                Item::Fn(f) if is_test(&f.attrs) => {
                    has_tests = true;
                    let start = f.attrs.iter().map(|a| line(a.pound_token.span)).min().unwrap_or_else(|| line(f.sig.fn_token.span));
                    let end = end_line(f.block.brace_token.span.close());
                    self.out.tests.push(TestFn {
                        file: self.path.to_owned(),
                        start,
                        end,
                        module: self.module.join("::"),
                        name: ident_name(&f.sig.ident),
                        source: verbatim(self.lines, start, end),
                    });
                }
                Item::Fn(f) => {
                    // The signature's first line includes any visibility written before it.
                    let sig = f.sig.span();
                    context.push(snippet(self.lines, line(sig), end_line(sig)));
                }
                Item::Use(u) => {
                    let s = u.span();
                    context.push(snippet(self.lines, line(s), end_line(s)));
                }
                Item::Struct(_) | Item::Enum(_) | Item::Union(_) | Item::Const(_) | Item::Static(_) | Item::Type(_) | Item::Trait(_) => {
                    // First line of the item after its attributes: `pub struct Foo {`, `const X: u64 = 3;`.
                    let ident = match item {
                        Item::Struct(s) => s.ident.span(),
                        Item::Enum(e) => e.ident.span(),
                        Item::Union(u) => u.ident.span(),
                        Item::Const(c) => c.ident.span(),
                        Item::Static(s) => s.ident.span(),
                        Item::Type(t) => t.ident.span(),
                        Item::Trait(t) => t.ident.span(),
                        _ => unreachable!(),
                    };
                    context.push(snippet(self.lines, line(ident), line(ident)));
                }
                Item::Macro(_) if !self.macros => {}
                Item::Macro(m) => {
                    let start = m.attrs.iter().map(|a| line(a.pound_token.span)).chain([line(m.mac.path.span())]).min().unwrap_or(0);
                    let end = end_line(m.span());
                    if let Some(ident) = &m.ident {
                        if m.mac.path.is_ident("macro_rules") {
                            let name = ident_name(ident);
                            match test_arms(m.mac.tokens.clone(), &name, scope) {
                                Some(arms) => {
                                    let tm = TestMacro { arms, source: verbatim(self.lines, start, end) };
                                    scope.insert(name.clone(), tm.clone());
                                    self.out.macros.insert(name, tm);
                                }
                                // A later definition of the same name shadows an earlier one.
                                None => {
                                    scope.remove(&name);
                                }
                            }
                        }
                        continue;
                    }
                    let Some(mac) = m.mac.path.segments.last().map(|s| ident_name(&s.ident)) else { continue };
                    let inv = Invocation {
                        mac,
                        args: call_args(m.mac.tokens.clone()),
                        module: self.module.join("::"),
                        start,
                        end,
                        source: verbatim(self.lines, start, end),
                    };
                    match scope.get(&inv.mac) {
                        Some(tm) => {
                            has_tests = true;
                            push_macro_test(&mut self.out.tests, self.path, tm, inv);
                        }
                        None if inv.args.iter().any(|a| matches!(a, Arg::Ident(_))) => {
                            has_tests = true;
                            self.out.invocations.push(inv);
                        }
                        None => {}
                    }
                }
                Item::Mod(m) => {
                    if let Some((_, items)) = &m.content {
                        self.module.push(ident_name(&m.ident));
                        self.items(items, &mut scope.clone());
                        self.module.pop();
                    }
                }
                _ => {}
            }
        }
        if has_tests {
            self.out.contexts.push((self.module.join("::"), context.join("\n")));
        }
    }
}

/// Splits a token stream at its top-level commas, except those between a closure's `|…|` (a `|`
/// that starts an argument, or follows `move` there, opens them).
fn split_commas(tokens: TokenStream) -> Vec<Vec<TokenTree>> {
    let mut out: Vec<Vec<TokenTree>> = vec![Vec::new()];
    let mut params = false;
    for t in tokens {
        let seg = out.last_mut().expect("never empty");
        match &t {
            TokenTree::Punct(p) if p.as_char() == ',' && !params => {
                out.push(Vec::new());
                continue;
            }
            TokenTree::Punct(p) if p.as_char() == '|' => {
                let opens = seg.is_empty() || matches!(seg.as_slice(), [TokenTree::Ident(m)] if m == "move");
                // `||` is one empty parameter list: it opens nothing.
                if params || (opens && p.spacing() == proc_macro2::Spacing::Alone) {
                    params = !params;
                }
            }
            _ => {}
        }
        seg.push(t);
    }
    if out.last().is_some_and(Vec::is_empty) {
        out.pop();
    }
    out
}

/// The arguments of a call.
fn call_args(tokens: TokenStream) -> Vec<Arg> {
    split_commas(tokens)
        .into_iter()
        .map(|seg| match seg.as_slice() {
            [TokenTree::Ident(i)] => Arg::Ident(ident_name(i)),
            [TokenTree::Punct(d), TokenTree::Ident(v)] if d.as_char() == '$' => Arg::Var(v.to_string()),
            _ => Arg::Other,
        })
        .collect()
}

/// The arms of a `macro_rules!` body: each matcher, per comma-separated position, and its transcriber.
fn macro_rules_arms(tokens: TokenStream) -> Vec<(Vec<Seg>, TokenStream)> {
    let toks: Vec<TokenTree> = tokens.into_iter().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < toks.len() {
        if let (TokenTree::Group(m), TokenTree::Punct(eq), TokenTree::Punct(gt), TokenTree::Group(t)) = (&toks[i], &toks[i + 1], &toks[i + 2], &toks[i + 3])
            && eq.as_char() == '='
            && gt.as_char() == '>'
        {
            let segs = split_commas(m.stream())
                .into_iter()
                .map(|seg| match seg.as_slice() {
                    [TokenTree::Punct(d), TokenTree::Ident(v), TokenTree::Punct(c), TokenTree::Ident(_)] if d.as_char() == '$' && c.as_char() == ':' => {
                        Seg::Var(v.to_string())
                    }
                    [TokenTree::Ident(l)] => Seg::Lit(ident_name(l)),
                    [TokenTree::Punct(d), TokenTree::Group(_), ..] if d.as_char() == '$' => Seg::Repeat,
                    _ => Seg::Other,
                })
                .collect();
            out.push((segs, t.stream()));
            i += 4;
        } else {
            i += 1;
        }
    }
    out
}

/// Whether an attribute's tokens (inside `#[...]`) mark a test: `test`, `tokio::test`, `rstest`, ...
/// but not `cfg(test)`.
fn is_test_attr_tokens(tokens: TokenStream) -> bool {
    let mut path = Vec::new();
    for t in tokens {
        match t {
            TokenTree::Ident(i) => path.push(i.to_string()),
            TokenTree::Punct(p) if p.as_char() == ':' => {}
            _ => break,
        }
    }
    path.last().is_some_and(|s| s == "test") || path.first().is_some_and(|s| s == "rstest" || s == "test_case")
}

/// The metavariable a transcriber names a test fn with: `#[test] fn $name()`.
fn test_fn_var(tokens: TokenStream) -> Option<String> {
    let toks: Vec<TokenTree> = tokens.into_iter().collect();
    let mut attr = false;
    let mut i = 0;
    while i < toks.len() {
        match &toks[i] {
            TokenTree::Punct(p) if p.as_char() == '#' => {
                if let Some(TokenTree::Group(g)) = toks.get(i + 1)
                    && g.delimiter() == Delimiter::Bracket
                {
                    attr |= is_test_attr_tokens(g.stream());
                    i += 2;
                    continue;
                }
            }
            TokenTree::Ident(f) if f == "fn" => {
                if attr
                    && let (Some(TokenTree::Punct(d)), Some(TokenTree::Ident(v))) = (toks.get(i + 1), toks.get(i + 2))
                    && d.as_char() == '$'
                {
                    return Some(v.to_string());
                }
                attr = false;
            }
            TokenTree::Group(g) => {
                if let Some(v) = test_fn_var(g.stream()) {
                    return Some(v);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Macro calls in a transcriber, `m!(a, $b, …)`: the callee and its arguments.
fn calls(tokens: TokenStream, out: &mut Vec<(String, Vec<Arg>)>) {
    let toks: Vec<TokenTree> = tokens.into_iter().collect();
    for (i, t) in toks.iter().enumerate() {
        if let (TokenTree::Ident(m), Some(TokenTree::Punct(bang)), Some(TokenTree::Group(g))) = (t, toks.get(i + 1), toks.get(i + 2))
            && bang.as_char() == '!'
        {
            out.push((ident_name(m), call_args(g.stream())));
        }
        if let TokenTree::Group(g) = t {
            calls(g.stream(), out);
        }
    }
}

/// For a `macro_rules!` definition: the arms that expand to a test fn, and which argument names it,
/// directly (`#[test] fn $name`) or through a call to itself or to a test macro in scope
/// (`matches!($name, $pat, $path, Options::default())`). `None` if no arm does.
fn test_arms(tokens: TokenStream, name: &str, scope: &TestMacros) -> Option<Vec<Arm>> {
    let raw = macro_rules_arms(tokens);
    let position = |segs: &[Seg], v: &str| segs.iter().position(|s| matches!(s, Seg::Var(x) if x == v));
    let mut found: Vec<Option<usize>> =
        raw.iter().map(|(segs, body)| test_fn_var(body.clone()).and_then(|v| position(segs, &v))).collect();
    let bodies: Vec<Vec<(String, Vec<Arg>)>> = raw
        .iter()
        .map(|(_, body)| {
            let mut c = Vec::new();
            calls(body.clone(), &mut c);
            c
        })
        .collect();
    // Calls to itself resolve against the arms found so far; repeat while that finds more.
    loop {
        let own = TestMacro {
            arms: raw.iter().zip(&found).filter_map(|((segs, _), n)| Some(Arm { segs: segs.clone(), name: (*n)? })).collect(),
            source: String::new(),
        };
        let mut grew = false;
        for (i, (segs, _)) in raw.iter().enumerate() {
            if found[i].is_some() {
                continue;
            }
            found[i] = bodies[i].iter().find_map(|(callee, args)| {
                let m = if callee == name { &own } else { scope.get(callee)? };
                let Arg::Var(v) = args.get(m.arm(args)?.name)? else { return None };
                position(segs, v)
            });
            grew |= found[i].is_some();
        }
        if !grew {
            break;
        }
    }
    let arms: Vec<Arm> = raw.into_iter().zip(found).filter_map(|((segs, _), n)| Some(Arm { segs, name: n? })).collect();
    (!arms.is_empty()).then_some(arms)
}

/// Inline module names a file declares without a body (`mod misc;`), by a plain line scan: in an
/// integration test root, each names a sibling file that is a module of that test, not a test of its own.
pub fn declared_mods(src: &str) -> Vec<String> {
    src.lines()
        .filter_map(|l| {
            let l = l.trim();
            let l = l.strip_prefix("pub ").or_else(|| l.strip_prefix("pub(crate) ")).unwrap_or(l);
            let name = l.strip_prefix("mod ")?.strip_suffix(';')?.trim();
            (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')).then(|| name.to_owned())
        })
        .collect()
}

/// What a named item is, for the coverage layer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Kind {
    /// A fn or method with a body; `konst` for a `const fn` (it may run at compile time).
    Fn { konst: bool },
    /// An impl block's own lines (header, where clause, braces): the names of its methods.
    Impl { methods: Vec<String> },
    /// Anything else that holds no executable body of its own: `struct`, `trait`, `const`, ...
    Other(&'static str),
    /// A test fn: shown, but never a changed item.
    Test,
    /// An inline module: shown, but never a changed item.
    Mod,
}

/// A named item and its line span.
#[derive(Clone, PartialEq, Eq)]
pub struct Named {
    /// `module::Type::method`, for display.
    pub path: String,
    /// Last segment without `!` (`next_at`, `Store`, `my_macro`).
    pub name: String,
    /// The impl or trait type a method, const or associated type belongs to.
    pub owner: Option<String>,
    pub kind: Kind,
    pub start: u32,
    pub end: u32,
}

impl Named {
    /// `Owner::name` or `name`: the key the coverage map stores functions under.
    pub fn key(&self) -> String {
        item_key(self.owner.as_deref(), &self.name)
    }
}

pub fn item_key(owner: Option<&str>, name: &str) -> String {
    match owner {
        Some(o) => format!("{o}::{name}"),
        None => name.to_owned(),
    }
}

/// The innermost named item enclosing each line of `ranges` (deduplicated, in line order).
/// Lines outside every item yield a single `None`.
pub fn items_at(file: &syn::File, base: &[String], ranges: &[(u32, u32)]) -> Vec<Option<Named>> {
    let named = named(file, base);
    let mut out: Vec<Option<Named>> = Vec::new();
    for l in ranges.iter().flat_map(|&(a, b)| a..=b) {
        let found = innermost(&named, l);
        if !out.iter().any(|o| o.as_ref() == found) {
            out.push(found.cloned());
        }
    }
    out
}

/// Every named item of a file, outermost first.
pub fn named(file: &syn::File, base: &[String]) -> Vec<Named> {
    let mut named = Vec::new();
    let mut module = base.to_vec();
    collect_named(&file.items, &mut module, &mut named);
    named
}

/// The smallest item enclosing line `l`; on a tie (one-line items) the most deeply nested.
pub fn innermost(named: &[Named], l: u32) -> Option<&Named> {
    named.iter().rev().filter(|n| n.start <= l && l <= n.end).min_by_key(|n| n.end - n.start)
}

/// Changed lines that sit outside every item, or directly inside an inline module.
#[derive(Default)]
pub struct Loose {
    /// The first such line that is code other than a private `use`: `pub use`, `mod x;`, an
    /// attribute, an item macro. Coverage cannot see what it changes.
    pub code: Option<u32>,
    /// Some such line belongs to a private `use`: it can change name resolution in this module
    /// and its children only.
    pub private_use: bool,
}

/// Classifies the changed lines of `ranges` that no fn, type or impl encloses; blank and comment
/// lines are skipped.
pub fn loose_lines(file: &syn::File, src: &str, ranges: &[(u32, u32)]) -> Loose {
    let named = named(file, &[]);
    let mut uses: Vec<(u32, u32)> = Vec::new();
    private_uses(&file.items, &mut uses);
    let lines: Vec<&str> = src.lines().collect();
    let mut out = Loose::default();
    for l in ranges.iter().flat_map(|&(a, b)| a..=b) {
        if innermost(&named, l).is_some_and(|n| n.kind != Kind::Mod) {
            continue;
        }
        let text = lines.get(l as usize - 1).map_or("", |s| s.trim());
        if text.is_empty() || ["//", "/*", "*"].iter().any(|p| text.starts_with(p)) {
            continue;
        }
        if uses.iter().any(|&(a, b)| a <= l && l <= b) {
            out.private_use = true;
        } else if out.code.is_none() {
            out.code = Some(l);
        }
    }
    out
}

fn private_uses(items: &[Item], out: &mut Vec<(u32, u32)>) {
    for item in items {
        match item {
            Item::Use(u) if matches!(u.vis, syn::Visibility::Inherited) => out.push((line(u.span()), end_line(u.span()))),
            Item::Mod(m) => {
                if let Some((_, items)) = &m.content {
                    private_uses(items, out);
                }
            }
            _ => {}
        }
    }
}

fn qualified(module: &[String], name: &str) -> String {
    if module.is_empty() {
        name.to_owned()
    } else {
        format!("{}::{name}", module.join("::"))
    }
}

fn self_type_name(ty: &Type) -> String {
    match ty {
        Type::Path(p) => p.path.segments.last().map(|s| ident_name(&s.ident)).unwrap_or_default(),
        Type::Reference(r) => self_type_name(&r.elem),
        _ => "_".to_owned(),
    }
}

fn collect_named(items: &[Item], module: &mut Vec<String>, out: &mut Vec<Named>) {
    let push = |out: &mut Vec<Named>, module: &[String], owner: Option<&str>, name: String, span: Span, kind: Kind| {
        let shown = match owner {
            Some(o) => format!("{o}::{name}"),
            None => name.clone(),
        };
        out.push(Named {
            path: qualified(module, &shown),
            name: name.trim_end_matches('!').to_owned(),
            owner: owner.map(str::to_owned),
            kind,
            start: line(span),
            end: end_line(span),
        });
    };
    let fn_kind = |sig: &syn::Signature| Kind::Fn { konst: sig.constness.is_some() };
    for item in items {
        match item {
            Item::Fn(f) => {
                let kind = if is_test(&f.attrs) { Kind::Test } else { fn_kind(&f.sig) };
                push(out, module, None, ident_name(&f.sig.ident), f.span(), kind);
            }
            Item::Struct(s) => push(out, module, None, ident_name(&s.ident), s.span(), Kind::Other("struct")),
            Item::Enum(e) => push(out, module, None, ident_name(&e.ident), e.span(), Kind::Other("enum")),
            Item::Union(u) => push(out, module, None, ident_name(&u.ident), u.span(), Kind::Other("union")),
            Item::Const(c) => push(out, module, None, ident_name(&c.ident), c.span(), Kind::Other("const")),
            Item::Static(s) => push(out, module, None, ident_name(&s.ident), s.span(), Kind::Other("static")),
            Item::Type(t) => push(out, module, None, ident_name(&t.ident), t.span(), Kind::Other("type alias")),
            Item::Macro(m) => {
                if let Some(ident) = &m.ident
                    && m.mac.path.is_ident("macro_rules")
                {
                    push(out, module, None, format!("{}!", ident_name(ident)), m.span(), Kind::Other("macro_rules"));
                }
            }
            Item::Trait(t) => {
                let tn = ident_name(&t.ident);
                push(out, module, None, tn.clone(), t.span(), Kind::Other("trait"));
                for ti in &t.items {
                    let (name, span, kind) = match ti {
                        TraitItem::Fn(f) if f.default.is_some() => (&f.sig.ident, f.span(), fn_kind(&f.sig)),
                        TraitItem::Fn(f) => (&f.sig.ident, f.span(), Kind::Other("trait fn signature")),
                        TraitItem::Const(c) => (&c.ident, c.span(), Kind::Other("associated const")),
                        TraitItem::Type(ty) => (&ty.ident, ty.span(), Kind::Other("associated type")),
                        _ => continue,
                    };
                    push(out, module, Some(&tn), ident_name(name), span, kind);
                }
            }
            Item::Impl(imp) => {
                let tn = self_type_name(&imp.self_ty);
                let methods = imp
                    .items
                    .iter()
                    .filter_map(|ii| if let ImplItem::Fn(f) = ii { Some(ident_name(&f.sig.ident)) } else { None })
                    .collect();
                push(out, module, None, tn.clone(), imp.span(), Kind::Impl { methods });
                for ii in &imp.items {
                    let (name, span, kind) = match ii {
                        ImplItem::Fn(f) => (&f.sig.ident, f.span(), fn_kind(&f.sig)),
                        ImplItem::Const(c) => (&c.ident, c.span(), Kind::Other("associated const")),
                        ImplItem::Type(ty) => (&ty.ident, ty.span(), Kind::Other("associated type")),
                        _ => continue,
                    };
                    push(out, module, Some(&tn), ident_name(name), span, kind);
                }
            }
            Item::Mod(m) => {
                let name = ident_name(&m.ident);
                if let Some((brace, items)) = &m.content {
                    let start = m.attrs.iter().map(|a| line(a.pound_token.span)).chain([line(m.mod_token.span)]).min().unwrap_or(0);
                    out.push(Named {
                        path: qualified(module, &name),
                        name: name.clone(),
                        owner: None,
                        kind: Kind::Mod,
                        start,
                        end: end_line(brace.span.close()),
                    });
                    module.push(name);
                    collect_named(items, module, out);
                    module.pop();
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(src: &str) -> Scanned {
        tests_in(&syn::parse_file(src).unwrap(), "src/lib.rs", &[], src, true)
    }

    fn names(tests: &[TestFn]) -> Vec<String> {
        tests.iter().map(|t| if t.module.is_empty() { t.name.clone() } else { format!("{}::{}", t.module, t.name) }).collect()
    }

    #[test]
    fn macro_generated_tests_are_skipped_unless_asked_for() {
        let src = "macro_rules! t {\n    ($name:ident) => { #[test] fn $name() {} };\n}\nt!(generated);\n#[test]\nfn literal() {}\n";
        let file = syn::parse_file(src).unwrap();
        let off = tests_in(&file, "src/lib.rs", &[], src, false);
        assert_eq!(names(&off.tests), ["literal"]);
        assert!(off.macros.is_empty() && off.invocations.is_empty());
        assert_eq!(names(&tests_in(&file, "src/lib.rs", &[], src, true).tests), ["generated", "literal"]);
    }

    #[test]
    fn macro_generated_tests_in_the_defining_file() {
        let src = r#"
#[cfg(test)]
mod tests {
    macro_rules! matches {
        ($name:ident, $pat:expr, $path:expr) => {
            matches!($name, $pat, $path, Options::default());
        };
        ($name:ident, $pat:expr, $path:expr, $options:expr) => {
            #[test]
            fn $name() {
                assert!(Glob::new($pat).unwrap().is_match($path));
            }
        };
    }
    macro_rules! helper {
        ($x:expr) => { $x + 1 };
    }

    #[test]
    fn literal() {}

    matches!(match1, "a", "a");
    #[cfg(unix)]
    matches!(match2, "*.rs",
        "src/lib.rs");
    #[cfg(not(unix))]
    matches!(match2, "*.rs", "src\\lib.rs");
    helper!(not_a_test);
}
"#;
        let s = scan(src);
        assert_eq!(names(&s.tests), ["tests::literal", "tests::match1", "tests::match2"]);
        let m2 = &s.tests[2];
        assert_eq!((m2.start, m2.end), (23, 25));
        assert!(m2.source.starts_with("    #[cfg(unix)]\n    matches!(match2"), "{}", m2.source);
        assert!(m2.source.contains("macro_rules! matches"), "the definition follows the invocation");
        assert!(s.invocations.iter().all(|i| i.mac == "helper"));
        assert_eq!(s.macros.keys().collect::<Vec<_>>(), ["matches"]);
    }

    #[test]
    fn delegation_to_another_test_macro_and_textual_scope() {
        let src = r#"
macro_rules! base {
    ($pat:expr, $name:ident) => {
        #[tokio::test]
        async fn $name() { run($pat).await }
    };
}
macro_rules! wrap {
    ($name:ident, $pat:expr) => { base!($pat, $name); };
}
mod a {
    wrap!(first, "x");
    base!("y", second);
    macro_rules! local {
        ($name:ident) => { #[test] fn $name() {} };
    }
    local!(third);
}
mod b {
    local!(not_in_scope);
}
macro_rules! cfg_only {
    ($name:ident) => { #[cfg(test)] fn $name() {} };
}
cfg_only!(not_a_test);
"#;
        let s = scan(src);
        assert_eq!(names(&s.tests), ["a::first", "a::second", "a::third"]);
        assert_eq!(s.macros["wrap"].arg(), 0);
        assert_eq!(s.macros["base"].arg(), 1);
        assert!(!s.macros.contains_key("cfg_only"));
        let pending: Vec<&str> = s.invocations.iter().map(|i| i.mac.as_str()).collect();
        assert_eq!(pending, ["local", "cfg_only"]);
    }

    #[test]
    fn invocations_resolve_with_another_files_macros() {
        let defs = scan(
            r#"
#[macro_export]
macro_rules! rgtest {
    ($name:ident, $fun:expr) => {
        #[test]
        fn $name() {
            let (dir, cmd) = setup(stringify!($name));
            $fun(dir, cmd);
        }
    };
}
"#,
        );
        let src = r#"
use crate::util::Dir;

rgtest!(r206, |dir: Dir, mut cmd: TestCommand| {
    dir.create("foo/bar.txt", "test");
    cmd.args(&["test", "-g", "*.txt"]);
});
"#;
        let s = tests_in(&syn::parse_file(src).unwrap(), "tests/regression.rs", &["regression".to_owned()], src, true);
        assert!(s.tests.is_empty());
        let mut tests = s.tests;
        resolve(s.invocations, &defs.macros, "tests/regression.rs", &mut tests);
        assert_eq!(names(&tests), ["regression::r206"]);
        assert_eq!((tests[0].start, tests[0].end), (4, 7));
        assert_eq!(s.contexts, [("regression".to_owned(), "use crate::util::Dir;".to_owned())]);
    }

    #[test]
    fn closure_commas_do_not_shift_later_arguments() {
        let id = |s: &str| Arg::Ident(s.to_owned());
        let args = call_args("a, |x, y: T| x + y, b, move |p, q| p | q, c, || 1, d, e | f, g".parse().unwrap());
        assert_eq!(args, [id("a"), Arg::Other, id("b"), Arg::Other, id("c"), Arg::Other, id("d"), Arg::Other, id("g")]);
    }

    #[test]
    fn arms_with_literal_tokens_name_the_test_elsewhere() {
        let src = r#"
mod tests {
    macro_rules! matched {
        ($name:ident, $types:expr, $path:expr) => {
            matched!($name, $types, $path, true);
        };
        (not, $name:ident, $types:expr, $path:expr) => {
            matched!($name, $types, $path, false);
        };
        ($name:ident, $types:expr, $path:expr, $matched:expr) => {
            #[test]
            fn $name() { assert_eq!($matched, check($types, $path)); }
        };
    }
    matched!(match1, types(), "a.rs");
    matched!(not, matchnot1, types(), "a.py");
    matched!(match2, types(), "b.rs", true);
    matched!(not, too, many, args, here, now);
}
"#;
        let s = scan(src);
        assert_eq!(names(&s.tests), ["tests::match1", "tests::matchnot1", "tests::match2"]);
        assert_eq!(s.macros["matched"].arms.iter().map(|a| a.name).collect::<Vec<_>>(), [0, 1, 0]);
    }

    #[test]
    fn declared_mods_lists_bodyless_modules() {
        let src = "#[macro_use]\nmod macros;\n// Corpora.\nmod hay;\npub mod misc;\nmod inline { }\nmod  spaced ;\n";
        assert_eq!(declared_mods(src), ["macros", "hay", "misc", "spaced"]);
    }
}
