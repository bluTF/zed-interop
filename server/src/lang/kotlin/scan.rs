//! The Kotlin recognizer: package, file annotations, type declarations (with headers parsed
//! by grammar to find their bodies) and `external fun` declarations.

use std::path::Path;

use super::super::jvm::{self, ContainerStack, Pending};
use super::lex;
use crate::lex::{NEWLINE_BEFORE, TokenKind, Tokens};
use crate::model::{Container, ContainerKind, Item, Role, ScannedFile, Span, Visibility};

const MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "internal",
    "external",
    "inline",
    "suspend",
    "tailrec",
    "operator",
    "infix",
    "override",
    "open",
    "final",
    "abstract",
    "sealed",
    "data",
    "enum",
    "annotation",
    "inner",
    "value",
    "const",
    "lateinit",
    "expect",
    "actual",
    "vararg",
    "noinline",
    "crossinline",
    "reified",
];

/// Returns the package of a Kotlin file, its file annotations and its `external fun`
/// declarations.
pub(super) fn scan(_path: &Path, source: &str) -> ScannedFile {
    let tokens = lex(source);
    let mut file = ScannedFile {
        package: Some(jvm::package_clause(&tokens, false).unwrap_or_default()),
        ..ScannedFile::default()
    };
    let mut containers = ContainerStack::default();
    let mut pending = Pending::default();
    let mut i = 0;
    while i < tokens.len() {
        containers.leave_passed(i);
        if let Some(annotated) = jvm::annotation_at(&tokens, i) {
            i = annotated.next;
            if annotated.target == Some("file") {
                if containers.is_empty() {
                    file.file_annotations.push(annotated.annotation);
                }
            } else {
                pending.push_annotation(annotated);
            }
            continue;
        }
        if tokens.kind(i) != Some(TokenKind::Ident) {
            pending.clear();
            i += 1;
            continue;
        }
        let word = tokens.text(i);
        if let Some((container, header)) = type_declaration(&tokens, i) {
            match header_end(&tokens, header) {
                Header::Body(open) => {
                    containers.enter(container, tokens.partner(open).unwrap_or(tokens.len()));
                    i = open + 1;
                }
                Header::None(end) => i = end,
            }
            pending.clear();
            continue;
        }
        if word == "fun" && !tokens.is_ident(i + 1, "interface") {
            if pending.has_modifier("external")
                && let Some(name) = function_name(&tokens, i + 1)
            {
                let visibility = if pending.has_modifier("private") {
                    Visibility::Private
                } else {
                    Visibility::Public
                };
                file.items.push(Item {
                    role: Role::Import,
                    name: tokens.ident(name).unwrap_or_default().to_string(),
                    name_span: ident_span(&tokens, name),
                    visibility,
                    annotations: std::mem::take(&mut pending.annotations),
                    containers: containers.containers(),
                    symbol: None,
                    string_spans: std::mem::take(&mut pending.string_spans),
                });
            }
            pending.clear();
            i += 1;
            continue;
        }
        if MODIFIERS.contains(&word) {
            pending.modifiers.push(word);
        } else {
            pending.clear();
        }
        i += 1;
    }
    file
}

/// The type declaration starting with the keyword at token `i`, and the index of the token
/// after its name: `class`/`interface` Name, `object` Name, `companion object [Name]`.
/// Class literals (`X::class`) and anonymous objects (`object : T`) are not declarations. The
/// name must be on the keyword's line.
fn type_declaration(tokens: &Tokens<'_>, i: usize) -> Option<(Container, usize)> {
    if jvm::is_class_literal(tokens, i) {
        return None;
    }
    let name_at = |j: usize| {
        tokens
            .ident(j)
            .filter(|_| !tokens.has_flag(j, NEWLINE_BEFORE))
            .map(str::to_string)
    };
    let container = |name: String, kind: ContainerKind| Container { name, kind };
    match tokens.text(i) {
        "class" => Some((container(name_at(i + 1)?, ContainerKind::Class), i + 2)),
        "interface" => Some((container(name_at(i + 1)?, ContainerKind::Interface), i + 2)),
        "object" if !tokens.is_ident(i.wrapping_sub(1), "companion") => {
            Some((container(name_at(i + 1)?, ContainerKind::Object), i + 2))
        }
        "companion" if tokens.is_ident(i + 1, "object") => Some(match name_at(i + 2) {
            Some(name) => (container(name, ContainerKind::Companion), i + 3),
            None => (
                container("Companion".to_string(), ContainerKind::Companion),
                i + 2,
            ),
        }),
        _ => None,
    }
}

enum Header {
    /// The header ends at this body `{`.
    Body(usize),
    /// The declaration has no body; scanning continues at this token.
    None(usize),
}

/// Parses a class header after the name, starting at token `j`: type parameters, a primary
/// constructor (with modifiers, annotations and `constructor`), supertypes (with constructor
/// calls and `by` delegation) and `where` constraints. The declaration has a body iff the next
/// token is `{`, on whatever line.
fn header_end(tokens: &Tokens<'_>, mut j: usize) -> Header {
    if tokens.is_punct(j, "<") {
        j = skip_angles(tokens, j);
    }
    let mut constructor = j;
    loop {
        if let Some(annotated) = jvm::annotation_at(tokens, constructor) {
            constructor = annotated.next;
        } else if tokens
            .ident(constructor)
            .is_some_and(|word| MODIFIERS.contains(&word))
        {
            constructor += 1;
        } else {
            break;
        }
    }
    if tokens.is_ident(constructor, "constructor") {
        j = constructor + 1;
    }
    if tokens.is_open(j, b'(') {
        j = skip_group(tokens, j);
    }
    if tokens.is_punct(j, ":") {
        j = skip_supertypes(tokens, j + 1);
    }
    if tokens.is_ident(j, "where") {
        j = skip_constraints(tokens, j + 1);
    }
    if tokens.is_open(j, b'{') {
        Header::Body(j)
    } else {
        Header::None(j)
    }
}

/// Skips a bracket group starting at the opener `j` (just the opener if it is unmatched).
fn skip_group(tokens: &Tokens<'_>, j: usize) -> usize {
    tokens.partner(j).map_or(j + 1, |close| close + 1)
}

/// Skips `<…>` starting at the `<` at `j`, counting nested angle brackets; stops early at a
/// `{` or `;`.
fn skip_angles(tokens: &Tokens<'_>, mut j: usize) -> usize {
    let mut depth = 0;
    while j < tokens.len() {
        if tokens.is_punct(j, "<") {
            depth += 1;
        } else if tokens.is_punct(j, ">") {
            depth -= 1;
            if depth == 0 {
                return j + 1;
            }
        } else if tokens.is_open(j, b'{') || tokens.is_punct(j, ";") {
            return j;
        } else if tokens.kind(j) == Some(TokenKind::Open) {
            j = skip_group(tokens, j);
            continue;
        }
        j += 1;
    }
    j
}

/// Skips a type reference: `Name(.Name)*` with type arguments, or a function type
/// `(…) -> Type`.
fn skip_type(tokens: &Tokens<'_>, mut j: usize) -> usize {
    if tokens.is_open(j, b'(') {
        j = skip_group(tokens, j);
        if tokens.is_punct(j, "->") {
            return skip_type(tokens, j + 1);
        }
        return j;
    }
    while tokens.ident(j).is_some() {
        j += 1;
        if tokens.is_punct(j, "<") {
            j = skip_angles(tokens, j);
        }
        if tokens.is_punct(j, ".") && tokens.ident(j + 1).is_some() {
            j += 1;
        } else {
            break;
        }
    }
    j
}

/// Skips a supertype list: entries separated by `,`, each a type with an optional constructor
/// call and an optional `by` delegate expression.
fn skip_supertypes(tokens: &Tokens<'_>, mut j: usize) -> usize {
    loop {
        while let Some(annotated) = jvm::annotation_at(tokens, j) {
            j = annotated.next;
        }
        j = skip_type(tokens, j);
        if tokens.is_open(j, b'(') {
            j = skip_group(tokens, j);
        }
        if tokens.is_ident(j, "by") {
            j = skip_delegate(tokens, j + 1);
        }
        if tokens.is_punct(j, ",") {
            j += 1;
        } else {
            return j;
        }
    }
}

/// Skips a delegate expression up to the next `,` or `{` outside brackets, or up to a line
/// break that does not continue the expression.
fn skip_delegate(tokens: &Tokens<'_>, mut j: usize) -> usize {
    let start = j;
    while j < tokens.len() {
        if tokens.is_punct(j, ",") || tokens.is_open(j, b'{') {
            return j;
        }
        if j > start && tokens.has_flag(j, NEWLINE_BEFORE) && !continues_line(tokens, j) {
            return j;
        }
        j = match tokens.kind(j) {
            Some(TokenKind::Open) => skip_group(tokens, j),
            _ => j + 1,
        };
    }
    j
}

/// Whether the line break before token `j` continues an expression: the previous token ends
/// with one of `,:(<.` or token `j` starts with one of `:,{(<.` or is `where`.
fn continues_line(tokens: &Tokens<'_>, j: usize) -> bool {
    let previous = tokens.text(j - 1);
    let next = tokens.text(j);
    previous.ends_with([',', ':', '(', '<', '.'])
        || next.starts_with([':', ',', '{', '(', '<', '.'])
        || next == "where"
}

/// Skips `where` constraints up to a `{` or a line break not following or preceding a `,`.
fn skip_constraints(tokens: &Tokens<'_>, mut j: usize) -> usize {
    while j < tokens.len() {
        if tokens.is_open(j, b'{') {
            return j;
        }
        if tokens.has_flag(j, NEWLINE_BEFORE)
            && !tokens.is_punct(j, ",")
            && !tokens.is_punct(j - 1, ",")
        {
            return j;
        }
        j = match tokens.kind(j) {
            Some(TokenKind::Open) => skip_group(tokens, j),
            _ => j + 1,
        };
    }
    j
}

/// The name token of a function declared after `fun` (at `j`): optional type parameters, a
/// receiver chain (`Foo.`, `Foo<T>.`, `Foo?.`), then the identifier directly before `(`.
fn function_name(tokens: &Tokens<'_>, mut j: usize) -> Option<usize> {
    if tokens.is_punct(j, "<") {
        j = skip_angles(tokens, j);
    }
    let start = j;
    while j < tokens.len() {
        if tokens.is_open(j, b'(') {
            return (j > start && tokens.ident(j - 1).is_some()).then_some(j - 1);
        }
        if tokens.ident(j).is_some() || tokens.is_punct(j, ".") || tokens.is_punct(j, "?") {
            j += 1;
        } else if tokens.is_punct(j, "<") {
            j = skip_angles(tokens, j);
        } else {
            return None;
        }
    }
    None
}

/// The span of an identifier token without the backticks of a quoted identifier.
fn ident_span(tokens: &Tokens<'_>, i: usize) -> Span {
    let span = tokens.span(i);
    if tokens.text(i).starts_with('`') && span.len() >= 2 {
        span.start + 1..span.end - 1
    } else {
        span
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lex::tests::random_text;
    use crate::model::Annotation;

    fn container(name: &str, kind: ContainerKind) -> Container {
        Container {
            name: name.to_string(),
            kind,
        }
    }

    fn containers(source: &str) -> Vec<Vec<Container>> {
        scan(Path::new("/A.kt"), source)
            .items
            .into_iter()
            .map(|item| item.containers)
            .collect()
    }

    fn names(source: &str) -> Vec<String> {
        scan(Path::new("/A.kt"), source)
            .items
            .into_iter()
            .map(|item| item.name)
            .collect()
    }

    fn annotation(name: &str, argument: Option<&str>) -> Annotation {
        Annotation {
            name: name.to_string(),
            argument: argument.map(str::to_string),
            named: Vec::new(),
        }
    }

    #[test]
    fn top_level_functions_have_no_containers() {
        let source = "package org.example\n\nprivate external fun Paint_nMake(): Long\n";
        let file = scan(Path::new("/Paint.kt"), source);
        assert_eq!(file.package.as_deref(), Some("org.example"));
        assert_eq!(file.items.len(), 1);
        let item = &file.items[0];
        assert_eq!(item.role, Role::Import);
        assert_eq!(item.name, "Paint_nMake");
        assert_eq!(&source[item.name_span.clone()], "Paint_nMake");
        assert!(item.containers.is_empty());
        assert_eq!(item.symbol, None);
    }

    #[test]
    fn companion_members() {
        let source = "package p\nclass RefCnt {\n  fun f() {}\n  companion object {\n    @JvmStatic\n    external fun _nGetFinalizer(): Long\n  }\n}\n";
        let file = scan(Path::new("/RefCnt.jvm.kt"), source);
        assert_eq!(
            file.items[0].containers,
            vec![
                container("RefCnt", ContainerKind::Class),
                container("Companion", ContainerKind::Companion),
            ]
        );
        assert_eq!(
            file.items[0].annotations,
            vec![annotation("JvmStatic", None)]
        );
        let named = "class A {\n  companion object Factory {\n    external fun f()\n  }\n}\n";
        assert_eq!(
            containers(named),
            vec![vec![
                container("A", ContainerKind::Class),
                container("Factory", ContainerKind::Companion),
            ]]
        );
    }

    #[test]
    fn objects_and_nested_classes() {
        let source = "package p\nobject OpenGLApi {\n  external fun glFinish()\n  class Inner(val x: Int) : Base() {\n    external fun inner()\n  }\n}\n";
        assert_eq!(
            containers(source),
            vec![
                vec![container("OpenGLApi", ContainerKind::Object)],
                vec![
                    container("OpenGLApi", ContainerKind::Object),
                    container("Inner", ContainerKind::Class),
                ],
            ]
        );
    }

    #[test]
    fn bodiless_classes_do_not_capture_later_declarations() {
        let source = "package p\nclass Empty(val x: Int)\nexternal fun later()\n";
        assert_eq!(containers(source), vec![Vec::<Container>::new()]);
        let annotated = "class Empty(val x: Int)\n@JvmName(\"x\") external fun later()\n";
        let items = scan(Path::new("/A.kt"), annotated).items;
        assert!(items[0].containers.is_empty());
        assert_eq!(items[0].annotations, vec![annotation("JvmName", Some("x"))]);
        let supertype = "class A : B()\nexternal fun later()\n";
        assert_eq!(containers(supertype), vec![Vec::<Container>::new()]);
    }

    #[test]
    fn detects_bodies_after_multi_line_headers() {
        let a = vec![vec![container("A", ContainerKind::Class)]];
        for source in [
            "class A(\n  x: Int\n) : B(),\n  C {\n  external fun f()\n}\n",
            "class A\n{\n  external fun f()\n}\n",
            "class A : B by d\n{\n  external fun f()\n}\n",
            "class A<T : Comparable<T>> where T : X {\n  external fun f()\n}\n",
            "class A<T>\n  where T : X,\n        T : Y\n{\n  external fun f()\n}\n",
            "class A @Inject private constructor(x: Int) : (Int) -> Unit, I by Impl(1) {\n  external fun f()\n}\n",
            "actual abstract class A actual constructor(\n  x: Long\n) : B(x), C {\n  external fun f()\n}\n",
            "enum class A(val x: Int) : I {\n  X(1);\n  external fun f()\n}\n",
        ] {
            assert_eq!(containers(source), a, "{source}");
        }
    }

    #[test]
    fn class_literals_and_anonymous_objects_are_not_containers() {
        let source = "class A {\n  val k = X::class\n  val o = object : Runnable { override fun run() {} }\n  external fun f()\n}\n";
        assert_eq!(
            containers(source),
            vec![vec![container("A", ContainerKind::Class)]]
        );
    }

    #[test]
    fn reads_annotations_and_visibility() {
        let source = "package p\nprivate external fun first(): Int\n\n@ExternalSymbolName(\"org_p_A__1nMake\")\n// comment\nprivate external fun A_nMake(): Long\n@JvmName(\"renamed\")\nexternal fun original()\n";
        let items = scan(Path::new("/A.kt"), source).items;
        assert!(items[0].annotations.is_empty());
        assert_eq!(items[0].visibility, Visibility::Private);
        assert_eq!(
            items[1].annotations,
            vec![annotation("ExternalSymbolName", Some("org_p_A__1nMake"))]
        );
        assert_eq!(items[1].visibility, Visibility::Private);
        assert_eq!(
            items[2].annotations,
            vec![annotation("JvmName", Some("renamed"))]
        );
        assert_eq!(items[2].visibility, Visibility::Public);
    }

    #[test]
    fn annotations_anywhere_in_the_prefix() {
        let source = "@kotlin.native.internal.ExternalSymbolName(\"s\")\nexternal fun f()\n@Suppress(\"x\")\nprivate\nexternal @JvmName(\"h\") fun g()\n";
        let items = scan(Path::new("/A.kt"), source).items;
        assert_eq!(
            items[0].annotations,
            vec![annotation("ExternalSymbolName", Some("s"))]
        );
        assert_eq!(
            items[1].annotations,
            vec![
                annotation("Suppress", Some("x")),
                annotation("JvmName", Some("h"))
            ]
        );
        assert_eq!(items[1].visibility, Visibility::Private);
    }

    #[test]
    fn receivers_and_type_parameters() {
        assert_eq!(
            names(
                "external fun Foo.bar()\nexternal fun <T> baz()\nexternal fun <T : Comparable<T>> Foo<T>?.qux()\nexternal fun incomplete\n"
            ),
            vec!["bar", "baz", "qux"]
        );
    }

    #[test]
    fn ignores_external_in_comments_strings_and_templates() {
        let source = "// external fun a()\n/* external fun b() */\nval s = \"external fun c()\"\nval t = \"${\"external fun d()\"}\"\nval u = \"\"\"\nexternal fun e()\n\"\"\"\nfun external() {}\n";
        assert!(names(source).is_empty());
    }

    #[test]
    fn unclosed_class_bodies_extend_to_the_end() {
        let source = "class A {\n  fun f() {}\n  external fun g()\n";
        assert_eq!(
            containers(source),
            vec![vec![container("A", ContainerKind::Class)]]
        );
    }

    #[test]
    fn honors_file_jvm_name_and_ignores_comments() {
        let source = "@file:JvmName(\"Bindings\")\npackage p\n// external fun commented()\nexternal fun real()\n";
        let file = scan(Path::new("/a.kt"), source);
        assert_eq!(
            file.file_annotations,
            vec![annotation("JvmName", Some("Bindings"))]
        );
        assert_eq!(file.items.len(), 1);
        assert_eq!(file.items[0].name, "real");
        assert!(file.items[0].annotations.is_empty());
    }

    #[test]
    fn backtick_names_are_unquoted() {
        let source = "external fun `quoted`()\n";
        let item = &scan(Path::new("/A.kt"), source).items[0];
        assert_eq!(item.name, "quoted");
        assert_eq!(&source[item.name_span.clone()], "quoted");
    }

    #[test]
    fn random_input_does_not_panic() {
        for seed in 1..50 {
            let text = random_text(seed, 2000);
            let _ = scan(Path::new("/A.kt"), &text);
        }
        // Deeply nested templates do not recurse.
        let nested = "\"${".repeat(100_000);
        assert_eq!(lex(&nested).len(), 1);
    }
}
