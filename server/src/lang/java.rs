//! Java: `native` methods are implemented in another language.

use std::path::Path;

use super::jvm::{self, ContainerStack, Pending};
use super::{Language, NameAt, NameScope};
use crate::lex::{self, Builder, Cursor, TokenKind, Tokens};
use crate::model::{Abi, Container, ContainerKind, Item, Role, ScannedFile, Span, Visibility};

pub(crate) const LANGUAGE: Language = Language {
    name: "Java",
    zed_languages: &["Java"],
    extensions: &["java"],
    abi: Abi::Jvm,
    name_scope: NameScope::Package { group: "jvm" },
    scan,
    find_calls: Some(find_calls),
    name_at,
};

fn name_at(source: &str, offset: usize) -> Option<NameAt> {
    let tokens = lex(source);
    let i = tokens.at(offset)?;
    Some(NameAt {
        name: tokens.ident(i)?.to_string(),
    })
}

/// Lexes Java source.
pub(crate) fn lex(source: &str) -> Tokens<'_> {
    let mut cursor = Cursor::new(source);
    let mut out = Builder::new();
    while let Some(byte) = cursor.peek(0) {
        let start = cursor.pos();
        match byte {
            b'\n' => {
                cursor.bump(1);
                out.trivia(true);
            }
            _ if byte.is_ascii_whitespace() => {
                cursor.bump(1);
                out.trivia(false);
            }
            b'/' if cursor.peek(1) == Some(b'/') => {
                cursor.skip_line_comment();
                out.trivia(false);
            }
            b'/' if cursor.peek(1) == Some(b'*') => {
                let newline = cursor.skip_block_comment(false);
                out.trivia(newline);
            }
            b'"' if cursor.rest().starts_with(b"\"\"\"") => {
                skip_text_block(&mut cursor);
                out.push(TokenKind::Str, start, cursor.pos());
            }
            b'"' => {
                cursor.skip_quoted(b'"', false);
                out.push(TokenKind::Str, start, cursor.pos());
            }
            b'\'' => match lex::char_literal_length(cursor.rest()) {
                Some(length) => {
                    cursor.bump(length);
                    out.push(TokenKind::Char, start, cursor.pos());
                }
                None => out.push_char(&mut cursor),
            },
            b'0'..=b'9' => {
                jvm::skip_number(&mut cursor);
                out.push(TokenKind::Number, start, cursor.pos());
            }
            b'.' if cursor.peek(1).is_some_and(|next| next.is_ascii_digit()) => {
                jvm::skip_number(&mut cursor);
                out.push(TokenKind::Number, start, cursor.pos());
            }
            _ if cursor.ident(true) => out.push(TokenKind::Ident, start, cursor.pos()),
            _ => out.push_char(&mut cursor),
        }
    }
    Tokens::new(source, out.tokens)
}

/// Skips a text block `"""…"""` (with escapes); quotes directly after the closing delimiter
/// belong to it. Unterminated text blocks extend to the end.
fn skip_text_block(cursor: &mut Cursor<'_>) {
    cursor.bump(3);
    while let Some(byte) = cursor.peek(0) {
        if cursor.eat(b"\"\"\"") {
            while cursor.peek(0) == Some(b'"') {
                cursor.bump(1);
            }
            return;
        }
        if byte == b'\\' {
            cursor.bump(2);
        } else {
            cursor.bump(1);
        }
    }
}

const MODIFIERS: &[&str] = &[
    "public",
    "protected",
    "private",
    "static",
    "final",
    "abstract",
    "native",
    "synchronized",
    "transient",
    "volatile",
    "strictfp",
    "default",
    "sealed",
];

/// Returns the package of a Java file and its `native` method declarations inside type
/// declarations.
fn scan(_path: &Path, source: &str) -> ScannedFile {
    let tokens = lex(source);
    let mut file = ScannedFile {
        package: Some(jvm::package_clause(&tokens, true).unwrap_or_default()),
        ..ScannedFile::default()
    };
    let mut containers = ContainerStack::default();
    let mut pending = Pending::default();
    let mut i = 0;
    while i < tokens.len() {
        containers.leave_passed(i);
        if let Some(annotated) = jvm::annotation_at(&tokens, i) {
            i = annotated.next;
            pending.push_annotation(annotated);
            continue;
        }
        let Some(word) = tokens.ident(i) else {
            pending.clear();
            i += 1;
            continue;
        };
        if let Some(kind) = container_kind(word)
            && !jvm::is_class_literal(&tokens, i)
            && let Some(name) = tokens.ident(i + 1)
        {
            let kind =
                if kind == ContainerKind::Interface || tokens.is_punct(i.wrapping_sub(1), "@") {
                    ContainerKind::Interface
                } else {
                    kind
                };
            match header_end(&tokens, i + 2) {
                Header::Body(open) => {
                    let close = tokens.partner(open).unwrap_or(tokens.len());
                    let container = Container {
                        name: name.to_string(),
                        kind,
                    };
                    containers.enter(container, close);
                    i = open + 1;
                }
                Header::None(end) => i = end,
            }
            pending.clear();
            continue;
        }
        if word == "native"
            && let Some((name, open)) = native_name(&tokens, i)
        {
            let private_after = (i + 1..name).any(|j| tokens.is_ident(j, "private"));
            if !containers.is_empty() {
                let visibility = if pending.has_modifier("private") || private_after {
                    Visibility::Private
                } else {
                    Visibility::Public
                };
                file.items.push(Item {
                    role: Role::Import,
                    name: tokens.text(name).to_string(),
                    name_span: tokens.span(name),
                    visibility,
                    annotations: std::mem::take(&mut pending.annotations),
                    containers: containers.containers(),
                    symbol: None,
                    string_spans: std::mem::take(&mut pending.string_spans),
                });
            }
            pending.clear();
            i = open + 1;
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

fn container_kind(keyword: &str) -> Option<ContainerKind> {
    match keyword {
        "class" => Some(ContainerKind::Class),
        "interface" => Some(ContainerKind::Interface),
        "enum" => Some(ContainerKind::Enum),
        "record" => Some(ContainerKind::Record),
        _ => None,
    }
}

enum Header {
    /// The header ends at this body `{`.
    Body(usize),
    /// The declaration has no body; scanning continues at this token.
    None(usize),
}

/// Finds the end of a type declaration header starting at token `j`: the first `{` outside
/// parentheses and brackets, or `;`, `=` or `}` if there is no body.
fn header_end(tokens: &Tokens<'_>, mut j: usize) -> Header {
    while j < tokens.len() {
        if tokens.is_open(j, b'{') {
            return Header::Body(j);
        }
        if tokens.is_punct(j, ";") || tokens.is_punct(j, "=") || tokens.is_close(j, b'}') {
            return Header::None(j);
        }
        j = match tokens.partner(j) {
            Some(close) if tokens.kind(j) == Some(TokenKind::Open) => close + 1,
            _ => j + 1,
        };
    }
    Header::None(j)
}

/// The name of the method declared after the `native` at token `i`: the identifier directly
/// before the first `(`, unless `;`, `=`, `{`, `}` or `)` comes first. Returns the indices of
/// the name and the `(`.
fn native_name(tokens: &Tokens<'_>, i: usize) -> Option<(usize, usize)> {
    let mut j = i + 1;
    while j < tokens.len() {
        if tokens.is_open(j, b'(') {
            return (j - 1 > i && tokens.kind(j - 1) == Some(TokenKind::Ident))
                .then_some((j - 1, j));
        }
        if tokens.is_punct(j, ";")
            || tokens.is_punct(j, "=")
            || tokens.is_open(j, b'{')
            || tokens.is_close(j, b'}')
            || tokens.is_close(j, b')')
        {
            return None;
        }
        j += 1;
    }
    None
}

/// Callers in Java need not name the declaring class (members called on instances or within the
/// class), so `_qualifier` is ignored.
fn find_calls(source: &str, name: &str, _qualifier: Option<&str>) -> Vec<Span> {
    lex::calls(&lex(source), name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lex::tests::random_text;

    fn container(name: &str, kind: ContainerKind) -> Container {
        Container {
            name: name.to_string(),
            kind,
        }
    }

    fn tokens(source: &str) -> Vec<(TokenKind, &str)> {
        let tokens = lex(source);
        (0..tokens.len())
            .map(|i| (tokens.kind(i).unwrap(), tokens.text(i)))
            .collect()
    }

    use TokenKind::{Char, Ident, Punct, Str};

    #[test]
    fn lexes_text_blocks_strings_and_chars() {
        let source = "a \"\"\"\n  \" \"\" { \\\"\"\" still\n  \"\"\" b";
        assert_eq!(
            tokens(source),
            vec![
                (Ident, "a"),
                (Str, "\"\"\"\n  \" \"\" { \\\"\"\" still\n  \"\"\""),
                (Ident, "b"),
            ]
        );
        assert_eq!(
            tokens("'\"' '\\'' \"//\" /* \" */ x"),
            vec![
                (Char, "'\"'"),
                (Char, "'\\''"),
                (Str, "\"//\""),
                (Ident, "x")
            ]
        );
        assert_eq!(
            tokens("\"\"\"\nx\"\"\"\"\" y"),
            vec![(Str, "\"\"\"\nx\"\"\"\"\""), (Ident, "y")]
        );
    }

    #[test]
    fn lexes_identifiers_and_annotations() {
        assert_eq!(
            tokens("@interface $x a$b ünï 1_000L 0x1F 1.5e-3d"),
            vec![
                (Punct, "@"),
                (Ident, "interface"),
                (Ident, "$x"),
                (Ident, "a$b"),
                (Ident, "ünï"),
                (TokenKind::Number, "1_000L"),
                (TokenKind::Number, "0x1F"),
                (TokenKind::Number, "1.5e-3d"),
            ]
        );
    }

    #[test]
    fn finds_native_methods_in_nested_classes() {
        let source = "package org.example;\n\npublic class Outer implements Runnable {\n  private static native long make(int x);\n  static class Inner {\n    public native void draw_it(String s);\n  }\n  // native void commented();\n}\n";
        let file = scan(Path::new("/Outer.java"), source);
        assert_eq!(file.package.as_deref(), Some("org.example"));
        assert_eq!(file.items.len(), 2);
        let make = &file.items[0];
        assert_eq!(make.name, "make");
        assert_eq!(&source[make.name_span.clone()], "make");
        assert_eq!(make.role, Role::Import);
        assert_eq!(make.visibility, Visibility::Private);
        assert_eq!(
            make.containers,
            vec![container("Outer", ContainerKind::Class)]
        );
        let draw = &file.items[1];
        assert_eq!(draw.name, "draw_it");
        assert_eq!(draw.visibility, Visibility::Public);
        assert_eq!(
            draw.containers,
            vec![
                container("Outer", ContainerKind::Class),
                container("Inner", ContainerKind::Class),
            ]
        );
    }

    #[test]
    fn container_kinds_follow_the_keyword() {
        let source = "package p;\ninterface I {\n  enum E { A;\n    native void e();\n  }\n}\nrecord R(int x) { native void r(); }\n@interface Ann { class C { native void c(); } }\n";
        let file = scan(Path::new("/I.java"), source);
        let kinds: Vec<Vec<ContainerKind>> = file
            .items
            .iter()
            .map(|item| {
                item.containers
                    .iter()
                    .map(|container| container.kind)
                    .collect()
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                vec![ContainerKind::Interface, ContainerKind::Enum],
                vec![ContainerKind::Record],
                vec![ContainerKind::Interface, ContainerKind::Class],
            ]
        );
    }

    #[test]
    fn class_literals_and_anonymous_classes_are_not_containers() {
        let source = "class A {\n  Object o = Foo.class;\n  void f() {\n    new Runnable() { native void g(); };\n  }\n  native void h();\n}\n";
        let file = scan(Path::new("/A.java"), source);
        let containers: Vec<Vec<Container>> = file
            .items
            .iter()
            .map(|item| item.containers.clone())
            .collect();
        assert_eq!(
            containers,
            vec![
                vec![container("A", ContainerKind::Class)],
                vec![container("A", ContainerKind::Class)],
            ]
        );
    }

    #[test]
    fn ignores_natives_outside_classes_and_in_comments_and_literals() {
        let source = "native void top();\nclass A {\n  // native void c();\n  String s = \"native void s();\";\n  String t = \"\"\"\n    native void t();\n    \"\"\";\n  /* native void b(); */\n}\n";
        assert!(scan(Path::new("/A.java"), source).items.is_empty());
    }

    #[test]
    fn modifiers_after_native_count_and_annotations_attach() {
        let source = "class A {\n  @Deprecated native private void f();\n  @SuppressWarnings(\"x\") public native void g();\n}\n";
        let items = scan(Path::new("/A.java"), source).items;
        assert_eq!(items[0].visibility, Visibility::Private);
        assert_eq!(items[0].annotations[0].name, "Deprecated");
        assert_eq!(items[1].visibility, Visibility::Public);
        assert_eq!(items[1].annotations[0].argument.as_deref(), Some("x"));
    }

    #[test]
    fn unterminated_class_bodies_extend_to_the_end() {
        let source = "class A {\n  void f() { }\n  native void g();\n";
        let items = scan(Path::new("/A.java"), source).items;
        assert_eq!(
            items[0].containers,
            vec![container("A", ContainerKind::Class)]
        );
    }

    #[test]
    fn files_without_a_package_have_the_empty_package() {
        let file = scan(Path::new("/A.java"), "class A { native void f(); }");
        assert_eq!(file.package.as_deref(), Some(""));
        assert_eq!(file.items.len(), 1);
        let file = scan(Path::new("/A.java"), "/* c */ package p.q;\nclass A {}");
        assert_eq!(file.package.as_deref(), Some("p.q"));
    }

    #[test]
    fn finds_names_outside_comments_and_literals() {
        let name = |marked: &str| {
            let offset = marked.find('|').expect("a cursor mark");
            name_at(&marked.replacen('|', "", 1), offset).map(|found| found.name)
        };
        assert_eq!(name("native void |draw$it();"), Some("draw$it".to_string()));
        assert_eq!(name("x.draw|(1);"), Some("draw".to_string()));
        assert_eq!(name("// |draw(1);"), None);
        assert_eq!(name("String s = \"|draw\";"), None);
        assert_eq!(name("String s = \"\"\"\n|draw\"\"\";"), None);
        assert_eq!(name("char c = '|d';"), None);
    }

    #[test]
    fn finds_calls_outside_comments_and_literals() {
        let source = "class A { void f() { make(1); make (2); // make(3)\n String s = \"make(4)\"; makeIt(5); } }";
        let calls: Vec<&str> = find_calls(source, "make", None)
            .into_iter()
            .map(|span| &source[span])
            .collect();
        assert_eq!(calls, vec!["make", "make"]);
    }

    #[test]
    fn random_input_does_not_panic() {
        for seed in 1..50 {
            let text = random_text(seed, 2000);
            let _ = scan(Path::new("/A.java"), &text);
        }
    }
}
