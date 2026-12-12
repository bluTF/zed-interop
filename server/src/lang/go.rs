//! cgo calls are imports at their use sites. Export directives name Go definitions.
use std::collections::HashSet;
use std::path::Path;

use super::{Language, NameAt, NameScope, c_family};
use crate::lex::{Builder, Cursor, NEWLINE_BEFORE, TokenKind, Tokens};
use crate::model::{Abi, Item, Role, ScannedFile, Span, Visibility};

pub(crate) const LANGUAGE: Language = Language {
    name: "Go",
    zed_languages: &["Go"],
    extensions: &["go"],
    abi: Abi::C,
    name_scope: NameScope::Symbol { role: Role::Import },
    scan,
    find_calls: None,
    name_at,
};

// The index resolves exports and preamble helpers by range. Only a
// direct call to a global C function can use symbol lookup as a fallback.
fn name_at(source: &str, offset: usize) -> Option<NameAt> {
    let parsed = lex(source);
    let i = parsed.tokens.at(offset)?;
    let name = parsed.tokens.ident(i)?;
    if !is_call(&parsed.tokens, i, name) {
        return None;
    }
    let preamble = parsed.preamble(source)?;
    (!preamble.types.contains(name)).then(|| NameAt { name: name.into() })
}

struct Parsed<'a> {
    tokens: Tokens<'a>,
    exports: Vec<(usize, Span)>,
    comments: Vec<Span>,
}

fn lex(source: &str) -> Parsed<'_> {
    let mut comments = Vec::new();
    let mut cursor = Cursor::new(source);
    let mut out = Builder::new();
    let mut exports = Vec::new();
    while let Some(byte) = cursor.peek(0) {
        let start = cursor.pos();
        let kind = match byte {
            _ if byte.is_ascii_whitespace() => {
                cursor.bump(1);
                out.trivia(byte == b'\n');
                continue;
            }
            b'/' if cursor.peek(1) == Some(b'/') => {
                cursor.skip_line_comment();
                comments.push(start..cursor.pos());
                let comment = &source[start..cursor.pos()];
                if let Some(rest) = comment.strip_prefix("//export ")
                    && source[..start]
                        .rsplit('\n')
                        .next()
                        .is_some_and(|line| line.trim().is_empty())
                {
                    let name = rest.trim();
                    let end = start + comment.trim_end().len();
                    exports.push((out.tokens.len(), end - name.len()..end));
                }
                out.trivia(false);
                continue;
            }
            b'/' if cursor.peek(1) == Some(b'*') => {
                out.trivia(cursor.skip_block_comment(false));
                comments.push(start..cursor.pos());
                continue;
            }
            b'`' => {
                cursor.bump(1);
                while !cursor.is_eof() && !cursor.eat(b"`") {
                    cursor.bump(1);
                }
                TokenKind::Str
            }
            b'"' | b'\'' => {
                cursor.skip_quoted(byte, false);
                if byte == b'"' {
                    TokenKind::Str
                } else {
                    TokenKind::Char
                }
            }
            _ if cursor.ident(false) => TokenKind::Ident,
            _ => {
                out.push_char(&mut cursor);
                continue;
            }
        };
        out.push(kind, start, cursor.pos());
    }
    Parsed {
        tokens: Tokens::new(source, out.tokens),
        exports,
        comments,
    }
}

struct Preamble<'a> {
    definitions: Vec<(Span, bool)>,
    includes: Vec<std::path::PathBuf>,
    types: HashSet<&'a str>,
}

impl<'a> Parsed<'a> {
    /// Token to which the cgo doc comment belongs, or None without a C import.
    fn c_import(&self) -> Option<usize> {
        let t = &self.tokens;
        let is_c = |i| matches!(t.text(i), "\"C\"" | "`C`");
        for i in 0..t.len() {
            if !t.is_ident(i, "import") {
                continue;
            }
            if is_c(i + 1) {
                return Some(i);
            }
            if t.is_open(i + 1, b'(')
                && let Some(j) = (i + 2..t.partner(i + 1).unwrap_or(t.len())).find(|&j| {
                    is_c(j)
                        && (j == i + 2 || t.is_punct(j - 1, ";") || t.has_flag(j, NEWLINE_BEFORE))
                })
            {
                return Some(j);
            }
        }
        None
    }

    /// Keep byte offsets stable by blanking the Go comment delimiters in place.
    fn preamble(&self, source: &'a str) -> Option<Preamble<'a>> {
        let end = self.tokens.span(self.c_import()?).start;
        let last = self.comments.partition_point(|span| span.end <= end);
        let mut start = end;
        let mut first = last;
        for span in self.comments[..last].iter().rev() {
            let gap = &source[span.end..start];
            if !gap.trim().is_empty() || gap.bytes().filter(|&b| b == b'\n').count() != 1 {
                break;
            }
            start = span.start;
            first -= 1;
        }
        let mut code = source[start..end].to_owned();
        for span in &self.comments[first..last] {
            let a = span.start - start;
            let b = span.end - start;
            if code[a..b].starts_with("/*") && code[a..b].ends_with("*/") {
                code.replace_range(b - 2..b, "  ");
            }
            code.replace_range(a..a + 2, "  ");
        }
        let mut types = type_names(&self.tokens);
        let (typedefs, includes) = c_family::preamble_declarations(&code);
        types.extend(
            typedefs
                .into_iter()
                .map(|span| &source[start + span.start..start + span.end]),
        );
        let definitions = c_family::preamble_definitions(&code)
            .map(|(span, exported)| (start + span.start..start + span.end, exported))
            .collect();
        Some(Preamble {
            definitions,
            types,
            includes,
        })
    }
}

// cgo conversions, generated type names and runtime helpers have no C definition.
fn pseudo(name: &str) -> bool {
    ["sizeof_", "struct_", "union_", "enum_"]
        .iter()
        .any(|p| name.starts_with(p))
        || matches!(
            name,
            "CString"
                | "CBytes"
                | "GoString"
                | "GoStringN"
                | "GoBytes"
                | "void"
                | "char"
                | "schar"
                | "uchar"
                | "short"
                | "ushort"
                | "int"
                | "uint"
                | "long"
                | "ulong"
                | "longlong"
                | "ulonglong"
                | "float"
                | "double"
                | "complexfloat"
                | "complexdouble"
                | "bool"
                | "_Bool"
                | "size_t"
                | "ptrdiff_t"
                | "intptr_t"
                | "uintptr_t"
                | "int8_t"
                | "int16_t"
                | "int32_t"
                | "int64_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
        )
}

fn is_call(t: &Tokens<'_>, i: usize, name: &str) -> bool {
    i >= 2
        && t.is_ident(i - 2, "C")
        && t.is_punct(i - 1, ".")
        && !t.is_punct(i.wrapping_sub(3), ".")
        && t.is_open(i + 1, b'(')
        && !t.has_flag(i - 1, NEWLINE_BEFORE)
        && !t.has_flag(i + 1, NEWLINE_BEFORE)
        && !pseudo(name)
}

// A cgo selector used as the type of a variable cannot also be a function
// in the same file. Avoid guessing types from suffixes such as "_int64".
fn type_names<'a>(t: &Tokens<'a>) -> HashSet<&'a str> {
    let mut names = HashSet::new();
    for i in 0..t.len() {
        let start = if t.is_ident(i, "var") || t.is_ident(i, "type") {
            i + 2
        } else if t.is_ident(i, "func") && t.ident(i + 1).is_some() && t.is_open(i + 2, b'(') {
            // A selector inside a parameter list denotes a type, except
            // inside an array bound or another nested expression.
            let mut j = i + 3;
            while j < t.partner(i + 2).unwrap_or(i + 3) {
                if t.kind(j) == Some(TokenKind::Open)
                    && let Some(end) = t.partner(j)
                {
                    j = end + 1;
                    continue;
                }
                if t.is_ident(j, "C")
                    && t.is_punct(j + 1, ".")
                    && let Some(name) = t.ident(j + 2)
                {
                    names.insert(name);
                }
                j += 1;
            }
            continue;
        } else {
            continue;
        };
        if t.ident(i + 1).is_some()
            && t.is_ident(start, "C")
            && t.is_punct(start + 1, ".")
            && !t.has_flag(start, NEWLINE_BEFORE)
            && let Some(name) = t.ident(start + 2)
        {
            names.insert(name);
        }
    }
    names
}

fn scan(_: &Path, source: &str) -> ScannedFile {
    let mut file = ScannedFile::default();
    let parsed = lex(source);
    let Some(Preamble {
        definitions,
        types,
        includes,
    }) = parsed.preamble(source)
    else {
        return file;
    };
    file.includes = includes;
    let Parsed {
        tokens: t, exports, ..
    } = parsed;
    let mut locals = HashSet::new();
    for (span, exported) in definitions {
        let name = &source[span.clone()];
        if !exported {
            locals.insert(name);
        }
        file.items.push(Item {
            role: Role::Export,
            name: name.into(),
            name_span: span,
            visibility: if exported {
                Visibility::Public
            } else {
                Visibility::FileLocal
            },
            symbol: exported.then(|| name.into()),
            annotations: Vec::new(),
            containers: Vec::new(),
            string_spans: Vec::new(),
        });
    }
    let mut called = HashSet::new();
    let mut directives = exports.into_iter().peekable();
    for i in 0..t.len() {
        let Some(name) = t.ident(i) else { continue };
        let mut string_spans = Vec::new();
        let role = if t.is_ident(i.wrapping_sub(1), "func") && t.is_open(i + 1, b'(') {
            let start = t.span(i - 1).start;
            while let Some((at, span)) = directives.next_if(|(at, _)| *at < i) {
                if at == i - 1
                    && &source[span.clone()] == name
                    && !source[span.end..start]
                        .lines()
                        .skip(1)
                        .any(|line| line.trim().is_empty())
                {
                    string_spans.push(span);
                }
            }
            if string_spans.is_empty() {
                continue;
            }
            Role::Export
        } else if is_call(&t, i, name) && !types.contains(name) {
            Role::Import
        } else {
            continue;
        };
        let local = role == Role::Import && locals.contains(name);
        if local {
            called.insert(name);
        }
        file.items.push(Item {
            role,
            name: name.into(),
            name_span: t.span(i),
            visibility: if local {
                Visibility::FileLocal
            } else {
                Visibility::Public
            },
            annotations: Vec::new(),
            containers: Vec::new(),
            symbol: (!local).then(|| name.into()),
            string_spans,
        });
    }
    file.items.retain(|item| {
        item.visibility != Visibility::FileLocal || called.contains(item.name.as_str())
    });
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_only_resolves_the_selected_c_function() {
        let source = "import `C`\nfunc f() { C.run(); run(); C.int(0) }";
        assert_eq!(
            name_at(source, source.find("run").unwrap()).unwrap().name,
            "run"
        );
        for needle in ["func", "C.run", "run(); C", "int"] {
            assert_eq!(name_at(source, source.find(needle).unwrap()), None);
        }
    }

    fn items(source: &str) -> Vec<Item> {
        scan(Path::new("x.go"), source).items
    }

    #[test]
    fn only_attached_matching_directives_export_functions() {
        let source = r#"import "C"
//export Other
func Wrong() {}
//export Detached

func Detached() {}
//export Method
func (r T) Method() {}
//export Do
func Do() {}
"#;
        let found = items(source);
        assert_eq!(found.len(), 1);
        let item = &found[0];
        assert_eq!(item.role, Role::Export);
        assert_eq!(item.symbol.as_deref(), Some("Do"));
        assert_eq!(item.name_span.start, source.rfind("Do").unwrap());
        assert_eq!(item.string_spans[0].start, source.find("Do").unwrap());
    }

    #[test]
    fn contiguous_line_comments_preserve_offsets_and_skip_conversions() {
        let source = r#"// int unrelated() { return 0; }

// typedef unsigned long count;
// static int wrap(count x) {
//     return x;
// }
import "C"
var n C.number
func f(p *C.handle) {
    C.wrap(C.count(1))
    C.number(2)
    C.handle(p)
    C.read_int64()
}"#;
        let found = items(source);
        assert_eq!(
            found
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>(),
            ["wrap", "wrap", "read_int64"]
        );
        assert_eq!(found[0].name_span.start, source.find("wrap").unwrap());
        assert_eq!(found[1].name_span.start, source.rfind("wrap").unwrap());
        for selector in ["C.count", "C.number", "C.handle"] {
            assert_eq!(name_at(source, source.rfind(selector).unwrap() + 2), None);
        }
    }

    #[test]
    fn function_pointer_casts_and_boolean_conversions_are_not_calls() {
        let source = r#"/*
typedef void (*callback_t)(int);
#include "lib/helpers.h"
# include <other.h>
// #include "ignored.h"
*/
import "C"
func f() { C.run(C.callback_t(C.fn), C.bool(true)) }"#;
        let file = scan(Path::new("x.go"), source);
        assert_eq!(
            file.includes,
            [Path::new("lib/helpers.h"), Path::new("other.h")]
        );
        assert_eq!(file.items.len(), 1);
        assert_eq!(file.items[0].name, "run");
        for name in ["C.callback_t", "C.bool"] {
            assert_eq!(name_at(source, source.find(name).unwrap() + 2), None);
        }
    }

    #[test]
    fn calls_require_the_cgo_import_in_this_file() {
        for prefix in [
            "",
            "import C \"other\"",
            "// import \"C\"",
            "import (\"fmt\")",
        ] {
            assert!(items(&format!("{prefix}\n//export F\nfunc F() {{ C.f() }}")).is_empty());
        }
    }

    #[test]
    fn indexes_each_call_but_skips_literals_helpers_and_conversions() {
        let source = r#"/* int wrapper() { return C.fake(); } */

import (
    "fmt"
    "C"
)
func run() {
    // C.foo()
    _ = `C.foo()\`
    _ = "C.foo()"
    _ = '\''
    obj.C.foo()
    _ = C.foo
    C.int(1); C.CString("x"); C.GoBytes(p, n); C.struct_point(x)
    C.foo(C.foo())
}"#;
        let found = items(source);
        assert_eq!(found.len(), 2);
        for item in &found {
            assert_eq!(item.role, Role::Import);
            assert_eq!(item.symbol.as_deref(), Some("foo"));
            assert_eq!(&source[item.name_span.clone()], "foo");
        }
        assert_eq!(found[1].name_span.start, source.rfind("foo").unwrap());
    }
}
