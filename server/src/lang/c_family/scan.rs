//! The C/C++ recognizer: function definitions whose name is a C linker symbol.

use std::path::Path;

use super::lex;
use super::macros::Macros;
use crate::lex::{TokenKind, Tokens};
use crate::model::{Item, Role, ScannedFile, Span, Visibility};

/// Names followed by `(` that do not start a function definition.
const NOT_FUNCTIONS: &[&str] = &[
    "alignas",
    "alignof",
    "catch",
    "co_await",
    "co_return",
    "co_yield",
    "decltype",
    "defined",
    "delete",
    "do",
    "else",
    "for",
    "if",
    "new",
    "noexcept",
    "requires",
    "return",
    "sizeof",
    "static_assert",
    "switch",
    "throw",
    "typeid",
    "while",
    "__attribute__",
    "__declspec",
];

/// Words that may come between a parameter list and a function body.
const TRAILING_QUALIFIERS: &[&str] = &[
    "const", "volatile", "override", "final", "mutable", "noexcept", "throw", "try",
];

/// Keywords that can directly precede a macro invocation in a statement, but never the name of
/// a function definition.
const STATEMENT_KEYWORDS: &[&str] = &[
    "case",
    "co_await",
    "co_return",
    "co_yield",
    "delete",
    "do",
    "else",
    "goto",
    "new",
    "return",
    "throw",
    "typedef",
    "using",
];

/// How far back a declaration's specifiers are searched for `static`, `extern "C"` and
/// `template` (in tokens, outside brackets).
const MAX_SPECIFIERS: usize = 64;

/// What an enclosing brace block means for the linkage of the definitions inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    /// `namespace name {` (also `inline namespace`, `namespace a::b`): C++ names are mangled
    /// with the namespace.
    Namespace,
    /// `namespace {`: everything inside has internal linkage.
    AnonymousNamespace,
    /// `extern "C" {` (`true`) or `extern "C++" {` (`false`).
    Linkage { c: bool },
    /// A class, struct, union or enum body: members are never C symbols.
    Class,
    /// Anything else (an initializer, a body whose header was not recognized): searched as if
    /// it were not there.
    Other,
}

/// Returns the function definitions of a file that define a C linker symbol, as exports of
/// that symbol. Bodies are skipped, so calls are not mistaken for definitions.
///
/// A definition defines a C symbol unless it is:
/// - qualified (`Class::f`) or inside a class body;
/// - `static`, a template, or in an anonymous namespace;
/// - in a named namespace without `extern "C"`;
/// - a macro invocation followed by a block (`TEST(a, b) {`, no return type).
///
/// Headers also retain static inline helpers for callers that include them.
/// Both `#if`/`#else` branches are seen. Local macros can supply pasted function names.
pub(super) fn scan(path: &Path, source: &str) -> ScannedFile {
    let header = matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("h" | "hpp" | "hh" | "hxx" | "h++" | "inl" | "ipp" | "cuh")
    );
    let items = definitions(source)
        .into_iter()
        .filter_map(|definition| {
            let visibility = definition.visibility?;
            if visibility == Visibility::Header && !header {
                return None;
            }
            let name = &source[definition.name_span.clone()];
            Some(Item {
                role: Role::Export,
                name: name.to_string(),
                symbol: (visibility == Visibility::Public)
                    .then(|| definition.pasted.unwrap_or_else(|| name.to_string())),
                name_span: definition.name_span,
                visibility,
                annotations: Vec::new(),
                containers: Vec::new(),
                string_spans: Vec::new(),
            })
        })
        .collect();
    ScannedFile {
        items,
        ..ScannedFile::default()
    }
}

/// A function definition (or a macro invocation shaped like one).
pub(super) struct Definition {
    pub(super) name_span: Span,
    /// Generated symbol, with the contributing macro argument as its source location.
    pub(super) pasted: Option<String>,
    /// Global, header-only, or absent for a non-linkable definition.
    pub(super) visibility: Option<Visibility>,
}

/// The function definitions of a C/C++ file, in source order.
pub(super) fn definitions(source: &str) -> Vec<Definition> {
    let mut macros = Macros::default();
    let tokens = Tokens::without_directives(source, lex::tokenize(source), |start, text| {
        macros.directive(start, text);
    });
    walk(&tokens, Some(&mut macros))
}

/// Inside a macro body, recognize pasted names but never expand another macro.
pub(super) fn walk(tokens: &Tokens<'_>, mut macros: Option<&mut Macros<'_>>) -> Vec<Definition> {
    let mut definitions = Vec::new();
    // Enclosing blocks with the index of their closing brace, outermost first.
    let mut blocks: Vec<(Block, usize)> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        while blocks.last().is_some_and(|&(_, close)| close < i) {
            blocks.pop();
        }
        if tokens.is_open(i, b'{') {
            // Not a function body (those are skipped below). A block whose brace is unmatched
            // (such as one of two `#if` branches opening it) is searched as if it were not
            // there.
            if let Some(close) = tokens.partner(i) {
                match block_kind(tokens, i) {
                    Block::Other => {}
                    block => blocks.push((block, close)),
                }
            }
            i += 1;
            continue;
        }
        if let Some(name) = tokens.ident(i)
            && tokens.is_open(i + 1, b'(')
            && !NOT_FUNCTIONS.contains(&name)
        {
            let Some(close) = tokens.partner(i + 1) else {
                i += 2;
                continue;
            };
            let body = skip_trailer(tokens, close + 1);
            if tokens.is_open(body, b'{') {
                let first = if macros.is_none() {
                    super::macros::name_start(tokens, i)
                } else {
                    i
                };
                definitions.push(Definition {
                    name_span: tokens.span(first).start..tokens.span(i).end,
                    pasted: None,
                    visibility: linkage(tokens, first, &blocks),
                });
                // Skip the body (also of a macro invocation: it holds statements or the members
                // of a class the macro declares); if it is unterminated, keep scanning inside it.
                i = tokens.partner(body).unwrap_or(body) + 1;
                continue;
            }
            if let Some(macros) = &mut macros
                && blocks
                    .iter()
                    .all(|(block, _)| *block == Block::Linkage { c: true })
            {
                macros.expand(tokens, i, close, &mut definitions);
            }
        }
        i += 1;
    }
    definitions
}

/// Skips qualifiers, a trailing return type or a constructor initializer list between a
/// parameter list and a body.
fn skip_trailer(tokens: &Tokens<'_>, mut j: usize) -> usize {
    loop {
        if tokens
            .ident(j)
            .is_some_and(|word| TRAILING_QUALIFIERS.contains(&word))
        {
            j += 1;
            if tokens.is_open(j, b'(')
                && let Some(close) = tokens.partner(j)
            {
                j = close + 1;
            }
            continue;
        }
        if tokens.is_punct(j, "->") {
            while j < tokens.len() && !tokens.is_open(j, b'{') && !tokens.is_punct(j, ";") {
                j += 1;
            }
            continue;
        }
        if tokens.is_punct(j, "&") {
            j += 1;
            continue;
        }
        if tokens.is_punct(j, ":") {
            return skip_initializers(tokens, j + 1);
        }
        return j;
    }
}

/// Skips the member and base initializers after the `:` of a constructor (`a(1), b{2}, B<T>(x)`)
/// up to the body's `{`; stops at `;` or a closing bracket, which no initializer list contains
/// (as in the `: g(2);` of a conditional expression).
fn skip_initializers(tokens: &Tokens<'_>, mut j: usize) -> usize {
    while j < tokens.len() {
        if tokens.is_open(j, b'{') {
            // `b{2}` initializes a member; a `{` after `)`, `}`, `:` or `,` is the body.
            let initializer =
                tokens.kind(j - 1) == Some(TokenKind::Ident) || tokens.is_punct(j - 1, ">");
            match tokens.partner(j) {
                Some(close) if initializer => j = close + 1,
                _ => return j,
            }
            continue;
        }
        if tokens.is_punct(j, ";") || tokens.kind(j) == Some(TokenKind::Close) {
            return j;
        }
        if tokens.kind(j) == Some(TokenKind::Open) {
            let Some(close) = tokens.partner(j) else {
                return j;
            };
            j = close;
        }
        j += 1;
    }
    j
}

/// Visibility of a function defined at token `i`, including header-only helpers,
/// given the enclosing blocks. It does not if it is a macro invocation followed by a block (its
/// name starts the declaration: `TEST(a, b) {`), a member function, a function in a named
/// namespace without C linkage, a `static` function, a function in an anonymous namespace or a
/// template.
fn linkage(tokens: &Tokens<'_>, i: usize, blocks: &[(Block, usize)]) -> Option<Visibility> {
    let mut start = i;
    if i > 0 && tokens.is_punct(i - 1, "::") {
        let qualifier = i.checked_sub(2);
        if qualifier
            .is_some_and(|q| tokens.kind(q) == Some(TokenKind::Ident) || tokens.is_punct(q, ">"))
        {
            // `Class::f`, `ns::f`, `Class<T>::f`, and `Class::~Class` below.
            return None;
        }
        // `::f`: the global namespace.
        start = i - 1;
    }
    if i > 0 && tokens.is_punct(i - 1, "~") {
        return None;
    }
    let previous = start.checked_sub(1)?;
    // A definition has a return type before its name; a name that starts the declaration is
    // a macro invocation.
    let has_specifiers = match tokens.kind(previous) {
        Some(TokenKind::Ident) => !STATEMENT_KEYWORDS.contains(&tokens.text(previous)),
        // A pointer or reference return type, template arguments, or a macro invocation in
        // the return type (`CVAPI(int) f() {`).
        Some(TokenKind::Punct) => ["*", "&", ">"].contains(&tokens.text(previous)),
        Some(TokenKind::Close) => tokens.is_close(previous, b')'),
        _ => false,
    };
    if !has_specifiers {
        return None;
    }

    let specifiers = Specifiers::before(tokens, previous);
    if specifiers.is_template || (specifiers.is_static && !specifiers.is_inline) {
        return None;
    }
    if blocks
        .iter()
        .any(|(block, _)| matches!(block, Block::AnonymousNamespace | Block::Class))
    {
        return None;
    }
    let linkage = specifiers.linkage.or_else(|| {
        blocks.iter().rev().find_map(|(block, _)| match block {
            Block::Linkage { c } => Some(*c),
            _ => None,
        })
    });
    let c = linkage.unwrap_or_else(|| !blocks.iter().any(|(block, _)| *block == Block::Namespace));
    c.then_some(if specifiers.is_static {
        Visibility::Header
    } else {
        Visibility::Public
    })
}

/// The linkage-relevant words among a declaration's specifiers.
#[derive(Default)]
struct Specifiers {
    is_static: bool,
    is_inline: bool,
    is_template: bool,
    /// `extern "C"` (`Some(true)`) or `extern "C++"` (`Some(false)`) on the declaration.
    linkage: Option<bool>,
}

impl Specifiers {
    /// Reads the specifiers from token `last` backwards to the start of the declaration (after
    /// `;`, `{`, `}` or an access specifier's `:`), skipping bracketed groups such as
    /// `__attribute__((…))` and macro arguments.
    fn before(tokens: &Tokens<'_>, last: usize) -> Self {
        let mut specifiers = Self::default();
        let mut k = last;
        for _ in 0..MAX_SPECIFIERS {
            match tokens.kind(k) {
                Some(TokenKind::Close) if !tokens.is_close(k, b'}') => match tokens.partner(k) {
                    Some(open) => k = open,
                    None => break,
                },
                Some(TokenKind::Ident) => match tokens.text(k) {
                    "static" => specifiers.is_static = true,
                    "inline" | "__inline" | "__inline__" => specifiers.is_inline = true,
                    "template" => specifiers.is_template = true,
                    "extern" => match tokens.text(k + 1) {
                        "\"C\"" => specifiers.linkage = Some(true),
                        "\"C++\"" => specifiers.linkage = Some(false),
                        _ => {}
                    },
                    _ => {}
                },
                Some(TokenKind::Open | TokenKind::Close) | None => break,
                _ if tokens.is_punct(k, ";") || tokens.is_punct(k, ":") => break,
                _ => {}
            }
            let Some(before) = k.checked_sub(1) else {
                break;
            };
            k = before;
        }
        specifiers
    }
}

/// What the block opened by the `{` at token `open` is, from its head: the tokens back to the
/// previous `;`, `{` or `}`. The keyword nearest to the brace decides (`template <class T>
/// struct S {` is a struct); an `=` after it makes the block an initializer.
fn block_kind(tokens: &Tokens<'_>, open: usize) -> Block {
    let mut k = open;
    // Whether an identifier comes between the keyword and the brace (a named namespace).
    let mut named = false;
    let mut assigned = false;
    while let Some(before) = k.checked_sub(1) {
        k = before;
        match tokens.kind(k) {
            Some(TokenKind::Close) if !tokens.is_close(k, b'}') => match tokens.partner(k) {
                Some(partner) => {
                    k = partner;
                    continue;
                }
                None => return Block::Other,
            },
            Some(TokenKind::Open | TokenKind::Close) => return Block::Other,
            _ if tokens.is_punct(k, ";") => return Block::Other,
            _ if tokens.is_punct(k, "=") => assigned = true,
            Some(TokenKind::Ident) => {
                let block = match tokens.text(k) {
                    "namespace" if named => Block::Namespace,
                    "namespace" => Block::AnonymousNamespace,
                    "class" | "struct" | "union" | "enum" => Block::Class,
                    "extern" => match tokens.text(k + 1) {
                        "\"C\"" => Block::Linkage { c: true },
                        "\"C++\"" => Block::Linkage { c: false },
                        _ => Block::Other,
                    },
                    _ => {
                        named = true;
                        continue;
                    }
                };
                return if assigned { Block::Other } else { block };
            }
            _ => {}
        }
    }
    Block::Other
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lex::tests::random_text;

    #[test]
    fn random_input_does_not_panic() {
        for seed in 1..50 {
            let text = random_text(seed, 2000);
            let _ = scan(Path::new("/a.cc"), &text);
        }
    }

    fn names(source: &str) -> Vec<String> {
        scan(Path::new("/a.cc"), source)
            .items
            .into_iter()
            .map(|item| item.name)
            .collect()
    }

    #[test]
    fn finds_jni_definitions_but_not_calls() {
        let source = r#"
#include <jni.h>
#define SKIKO_EXPORT extern "C"
extern "C" JNIEXPORT jlong JNICALL
Java_org_example_PaintKt_Paint_1nMake(JNIEnv* env, jclass) {
    if (env) { return helper(1); }
    return 0;
}
SKIKO_EXPORT KNativePointer org_example_Paint__1nMake() {
    return reinterpret_cast<KNativePointer>(new SkPaint());
}
JNIEXPORT void JNICALL Java_p_C_m(JNIEnv*, jobject); // declaration only
"#;
        assert_eq!(
            names(source),
            vec![
                "Java_org_example_PaintKt_Paint_1nMake",
                "org_example_Paint__1nMake"
            ]
        );
    }

    #[test]
    fn handles_qualifiers_and_trailing_return_types() {
        let source = "namespace a { extern \"C\" { int f() noexcept { return 1; } } }\nauto g() -> int { return 2; }\nint h() const & { }\nvoid k() try { } catch (...) { }";
        assert_eq!(names(source), vec!["f", "g", "h", "k"]);
    }

    #[test]
    fn records_spans_of_names_on_their_own_line() {
        let source = "extern \"C\" JNIEXPORT void JNICALL\nJava_p_C_m(JNIEnv* env) {\n}\n";
        let items = scan(Path::new("/a.cc"), source).items;
        let start = source.find("Java_").unwrap();
        assert_eq!(items[0].name_span, start..start + "Java_p_C_m".len());
    }

    #[test]
    fn definitions_export_their_symbol() {
        let file = scan(Path::new("/a.c"), "int f(void) { return 0; }");
        assert_eq!(file.package, None);
        assert_eq!(
            file.items,
            vec![Item {
                role: Role::Export,
                name: "f".to_string(),
                name_span: 4..5,
                visibility: Visibility::Public,
                annotations: Vec::new(),
                containers: Vec::new(),
                symbol: Some("f".to_string()),
                string_spans: Vec::new(),
            }]
        );
    }

    #[test]
    fn prototypes_and_calls_are_not_definitions() {
        assert!(names("void f(int x);\nint g(void);").is_empty());
        assert_eq!(names("void f() { g(1); if (x) { h(); } }"), vec!["f"]);
    }

    #[test]
    fn recovers_from_unbalanced_preprocessor_branches() {
        let source = "#ifdef A\nvoid f(int a) {\n#else\nvoid f(int a, int b) {\n#endif\n  return;\n}\nvoid g() {}\n";
        assert_eq!(names(source), vec!["f", "f", "g"]);
    }

    #[test]
    fn recovers_from_unterminated_parameter_lists() {
        assert_eq!(names("void f(int a {\n}\nvoid g() {}\n"), vec!["g"]);
    }

    #[test]
    fn literals_and_directives_with_braces_do_not_hide_definitions() {
        let source = "const char* s = R\"x(a)\" { b)x\";\n#define BODY(x) { x }\n#if X\n}\n#endif\nint f() { return 1; }\n";
        assert_eq!(names(source), vec!["f"]);
        assert_eq!(
            names("void f()\n#if A\n{\n#else\n{\n#endif\n}\n"),
            vec!["f"]
        );
    }

    #[test]
    fn objective_c_methods_do_not_crash() {
        // Objective-C method definitions have no `name(` shape; nothing is found.
        assert!(names("@implementation A\n- (void)foo { }\n@end\n").is_empty());
    }

    #[test]
    fn constructor_initializer_lists_are_not_definitions() {
        let source = "Foo::Foo() : a(1), b{2}, Base<T>(x), c(f(y)) { init(); }\n\
                      Bar::Bar(int x) try : d(x) { } catch (...) { }\n\
                      int after() { return 0; }\n\
                      int v = c ? f(1) : g(2);\n\
                      void last() {}\n";
        assert_eq!(names(source), vec!["after", "last"]);
    }

    #[test]
    fn static_functions_and_anonymous_namespaces_are_internal() {
        let source = "static void s() {}\n\
                      static inline JNIEXPORT jint JNICALL Java_p_C_s(JNIEnv*) { return 0; }\n\
                      __attribute__((unused)) static void attributed() {}\n\
                      namespace { void anonymous() {} extern \"C\" void anonymous_c() {} }\n\
                      int x = 0; void exported() {}\n\
                      template <typename T> void templated(T) {}\n";
        assert_eq!(names(source), vec!["exported"]);
    }

    #[test]
    fn macro_invocations_with_a_block_are_not_definitions() {
        let source = "TEST(Suite, Name) { EXPECT_TRUE(f()); }\n\
                      TEST_F(Fixture, Name) {\n  FOR_EACH(x) { use(x); }\n}\n\
                      int a; BENCHMARK(b) {}\n\
                      JSON_MAPPER(Mode) { Mode FromJson(int j) { return Mode(j); } };\n\
                      CVAPI(ExceptionStatus) core_Mat_new1(cv::Mat **returnValue) { return 0; }\n\
                      JNIEXPORT jint JNICALL\nJava_p_C_m(JNIEnv *env) { return 0; }\n\
                      int* pointer() { return 0; }\n\
                      std::vector<int> templated_return() { return {}; }\n\
                      void (*callback(void))(int) { return 0; }\n";
        assert_eq!(
            names(source),
            vec!["core_Mat_new1", "Java_p_C_m", "pointer", "templated_return"]
        );
    }

    #[test]
    fn member_functions_are_not_c_symbols() {
        let source = "struct S { void inline_member() {} S() : x(0) {} int x; };\n\
                      class W : public Base { public: BOOL GetWindowRect(RECT* r) const { return 0; } };\n\
                      BOOL Window::SetFocus() { return 0; }\n\
                      Window::~Window() {}\n\
                      template <class T> void Box<T>::get() {}\n\
                      typedef struct { int (*f)(void); } Table;\n\
                      extern \"C\" { struct Ext { void m() {} }; void c_function() {} }\n\
                      ::GetFocus() {}\n";
        assert_eq!(names(source), vec!["c_function"]);
    }

    #[test]
    fn named_namespaces_mangle_unless_extern_c() {
        let source = "namespace ns { void mangled() {}\n\
                      extern \"C\" JNIEXPORT void JNICALL Java_p_C_ns(JNIEnv*) {}\n\
                      extern \"C\" { void in_block() {} extern \"C++\" { void cpp() {} } }\n\
                      inline namespace v1 { void inner() {} } }\n\
                      extern \"C\" { namespace outer { void c_linkage() {} } }\n\
                      namespace a::b { void nested() {} }\n\
                      void global() {}\n";
        assert_eq!(
            names(source),
            vec!["Java_p_C_ns", "in_block", "c_linkage", "global"]
        );
    }

    #[test]
    fn blocks_with_unmatched_braces_do_not_change_linkage() {
        // Two branches open a namespace, one brace closes it: the unmatched one is ignored.
        let source = "#if A\nnamespace x {\n#else\nnamespace y {\n#endif\nvoid in_namespace() {}\n}\nvoid after() {}\n\
                      #if B\nclass C : public D {\n#else\nclass C {\n#endif\nvoid member() {}\n};\nvoid last() {}\n";
        assert_eq!(names(source), vec!["after", "last"]);
    }

    #[test]
    fn classifies_blocks_by_their_head() {
        let kind = |source: &str| {
            let tokens = lex::lex(source);
            let open = (0..tokens.len())
                .rfind(|&i| tokens.is_open(i, b'{'))
                .unwrap();
            block_kind(&tokens, open)
        };
        assert_eq!(kind("namespace a {"), Block::Namespace);
        assert_eq!(
            kind("inline namespace a::b [[deprecated]] {"),
            Block::Namespace
        );
        assert_eq!(kind("namespace {"), Block::AnonymousNamespace);
        assert_eq!(kind("extern \"C\" {"), Block::Linkage { c: true });
        assert_eq!(kind("extern \"C++\" {"), Block::Linkage { c: false });
        assert_eq!(kind("template <class T> struct S : B<T> {"), Block::Class);
        assert_eq!(kind("enum class E : int {"), Block::Class);
        assert_eq!(kind("struct S s = {"), Block::Other);
        assert_eq!(kind("int a[] = {"), Block::Other);
        assert_eq!(kind("x; {"), Block::Other);
        assert_eq!(kind("TEST(a, b) {"), Block::Other);
    }
}
