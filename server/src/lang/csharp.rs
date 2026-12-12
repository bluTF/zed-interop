//! C#: P/Invoke declarations (`[DllImport]`, `[LibraryImport]`) are implemented by native
//! functions looked up by name, and `[UnmanagedCallersOnly(EntryPoint = "…")]` methods are
//! exported under a C name (Native AOT).
//!
//! The items are C-ABI functions, so the language's ABI is `C`: imports and exports carry the
//! C symbol they name or define.

mod constants;
mod lex;
mod scan;

use super::{Language, NameAt, NameScope};
use crate::lex::{self as tokens, TokenKind};
use crate::model::{Abi, Span};

pub(crate) use lex::lex;

pub(crate) const LANGUAGE: Language = Language {
    name: "C#",
    zed_languages: &["CSharp"],
    extensions: &["cs"],
    abi: Abi::C,
    // All C# files share one (empty) package; see `scan::scan`.
    name_scope: NameScope::Package { group: "dotnet" },
    scan: scan::scan,
    find_calls: Some(find_calls),
    name_at,
};

/// An identifier (`@name` without the `@`), also in an interpolation hole (`$"{F()}"`).
fn name_at(source: &str, offset: usize) -> Option<NameAt> {
    let tokens = lex(source);
    let i = tokens.at(offset)?;
    match tokens.kind(i)? {
        TokenKind::Ident => Some(NameAt {
            name: tokens.ident(i)?.to_string(),
        }),
        TokenKind::Str => {
            let holes = lex::string_holes(tokens.text(i));
            tokens::name_in_hole(source, tokens.span(i), offset, holes, name_at)
        }
        _ => None,
    }
}

/// Keywords after which `name(` is a call; after other identifiers (types) it is a declaration.
const BEFORE_CALLS: &[&str] = &[
    "return",
    "await",
    "throw",
    "yield",
    "else",
    "in",
    "is",
    "as",
    "case",
    "when",
    "not",
    "and",
    "or",
    "select",
    "where",
    "let",
    "orderby",
    "ascending",
    "descending",
    "group",
    "by",
    "on",
    "equals",
    "into",
    "with",
];

/// Calls of `name`; with a `qualifier` (in files other than the declaring one), only calls
/// qualified with the declaring type (`Type.name(…)`, also `Outer.Type.name(…)`) and unqualified
/// calls inside a type of that name (another part of a `partial` class), since P/Invoke
/// declarations and exports are static members. This keeps calls of unrelated methods with
/// common names, such as `stream.Read(…)`, out of the results.
fn find_calls(source: &str, name: &str, qualifier: Option<&str>) -> Vec<Span> {
    // Callers are searched in every C# file, most of which do not mention the name as a word
    // (`Sys` is part of `System` in almost every file).
    if !crate::lex::contains_word(source, name)
        || qualifier.is_some_and(|qualifier| !crate::lex::contains_word(source, qualifier))
    {
        return Vec::new();
    }
    let tokens = lex(source);
    // The closing braces of the types named `qualifier` around the current token.
    let mut in_qualifier: Vec<usize> = Vec::new();
    let mut calls = Vec::new();
    for i in 0..tokens.len() {
        while in_qualifier.last().is_some_and(|&close| close < i) {
            in_qualifier.pop();
        }
        if let Some(qualifier) = qualifier
            && let Some((_, type_name, open)) = scan::type_declaration(&tokens, i)
            && type_name == qualifier
        {
            in_qualifier.push(tokens.partner(open).unwrap_or(tokens.len()));
        }
        let inside = !in_qualifier.is_empty();
        if tokens.kind(i) == Some(TokenKind::Str) {
            calls.extend(tokens::calls_in_literal(
                &tokens,
                i,
                name,
                lex::string_holes,
                |code| {
                    let inner = lex(code);
                    (0..inner.len())
                        .filter(|&j| is_call(&inner, j, name, qualifier, inside))
                        .map(|j| inner.span(j))
                        .collect()
                },
            ));
        } else if is_call(&tokens, i, name, qualifier, inside) {
            calls.push(tokens.span(i));
        }
    }
    calls
}

fn is_call(
    tokens: &tokens::Tokens<'_>,
    i: usize,
    name: &str,
    qualifier: Option<&str>,
    inside: bool,
) -> bool {
    if tokens.ident(i) != Some(name) || !tokens.is_open(i + 1, b'(') {
        return false;
    }
    // A type before the name indicates a method declaration.
    let before = i.wrapping_sub(1);
    if tokens
        .ident(before)
        .is_some_and(|word| !BEFORE_CALLS.contains(&word))
    {
        return false;
    }
    match qualifier {
        None => true,
        Some(qualifier) if tokens.is_punct(before, ".") => {
            tokens.ident(i.wrapping_sub(2)) == Some(qualifier)
        }
        Some(_) => inside,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The name at the `|` in `marked`.
    fn name(marked: &str) -> Option<String> {
        let offset = marked.find('|').expect("a cursor mark");
        name_at(&marked.replacen('|', "", 1), offset).map(|found| found.name)
    }

    #[test]
    fn finds_names_outside_comments_and_strings() {
        assert_eq!(name("static extern int |Read();"), Some("Read".to_string()));
        assert_eq!(name("Interop.Sys.Read|(fd);"), Some("Read".to_string()));
        assert_eq!(
            name("static extern void @|private();"),
            Some("private".to_string())
        );
        assert_eq!(name("// |Read()"), None);
        assert_eq!(name("var s = \"|Read()\";"), None);
        assert_eq!(name("var s = @\"a \"\" |Read\";"), None);
        assert_eq!(name("#region |Read"), None);
    }

    #[test]
    fn finds_names_in_interpolation_holes() {
        assert_eq!(name("var s = $\"{|F()}\";"), Some("F".to_string()));
        assert_eq!(name("var s = $\"{{|F()}}\";"), None, "escaped braces");
        assert_eq!(
            name("var s = $@\"{x} {N.|G(\"{\")}\";"),
            Some("G".to_string())
        );
        assert_eq!(name("var s = $\"{a:|F2}\";"), None, "format specifier");
        assert_eq!(name("var s = $\"{|a:F2}\";"), Some("a".to_string()));
        assert_eq!(
            name("var s = $$\"\"\"{{|F()}}\"\"\";"),
            Some("F".to_string())
        );
        assert_eq!(name("var s = $\"{$\"{|H()}\"}\";"), Some("H".to_string()));
        assert_eq!(name("var s = $\"|{F()}\";"), None);
    }

    #[test]
    fn finds_calls_in_code_and_interpolations() {
        let source = "g();\n  g();\n  N.g ();\n  // g()\n  var s = $\"{g()}\";\n  \
                      var t = \"g()\";\n  gg();\n  @g();\n  g<int>();\n}\n";
        assert_eq!(
            lines(source, find_calls(source, "g", None)),
            vec![1, 2, 3, 5, 8]
        );
        assert!(find_calls(source, "absent", None).is_empty());
    }

    #[test]
    fn nested_interpolations_preserve_qualifiers_and_offsets() {
        let source = r#"$"{{Sys.Read()}} {other.Read()} {$"{Sys.Read()}"}""#;
        let start = source.rfind("Read").unwrap();
        assert_eq!(
            find_calls(source, "Read", Some("Sys")),
            vec![start..start + 4]
        );
    }

    /// 1-based line numbers of `spans`.
    fn lines(source: &str, spans: Vec<Span>) -> Vec<usize> {
        spans
            .iter()
            .map(|span| source[..span.start].matches('\n').count() + 1)
            .collect()
    }

    #[test]
    fn calls_in_other_files_must_name_the_declaring_type() {
        let source = "class C {\n  void M() {\n    Read(fd);\n    stream.Read(b);\n    \
                      Interop.Sys.Read(fd);\n    Sys . Read (fd);\n    Other.Read(fd);\n  }\n}\n";
        assert_eq!(
            lines(source, find_calls(source, "Read", None)),
            vec![3, 4, 5, 6, 7]
        );
        assert_eq!(
            lines(source, find_calls(source, "Read", Some("Sys"))),
            vec![5, 6]
        );
        assert!(find_calls(source, "Read", Some("Absent")).is_empty());
    }

    #[test]
    fn unqualified_calls_count_inside_a_type_of_the_qualifier_name() {
        let source = "static partial class Sys {\n  void M() {\n    Read(fd);\n    s.Read(b);\n  }\n\
                      class Inner { void N() => Read(fd); }\n  static int Read(Span<byte> b) => 0;\n\
                      static int Twice() { return Read(1) + await Read(2); }\n}\n\
                      class Other { void M() => Read(fd); }\n";
        assert_eq!(
            lines(source, find_calls(source, "Read", Some("Sys"))),
            vec![3, 6, 8, 8]
        );
    }
}
