//! Kotlin: `external fun` declarations are implemented in another language.

mod lex;
mod scan;

use super::{Language, NameAt, NameScope};
use crate::lex::{self as tokens, TokenKind};
use crate::model::{Abi, Span};

pub(crate) use lex::lex;

pub(crate) const LANGUAGE: Language = Language {
    name: "Kotlin",
    zed_languages: &["Kotlin"],
    extensions: &["kt"],
    abi: Abi::Jvm,
    name_scope: NameScope::Package { group: "jvm" },
    scan: scan::scan,
    find_calls: Some(find_calls),
    name_at,
};

/// An identifier (backticks removed), also in a string template (`"${f()}"`, `"$x"`).
fn name_at(source: &str, offset: usize) -> Option<NameAt> {
    let tokens = lex(source);
    let i = tokens.at(offset)?;
    match tokens.kind(i)? {
        TokenKind::Ident => Some(NameAt {
            name: tokens.ident(i)?.to_string(),
        }),
        TokenKind::Str => {
            let literal = tokens.span(i);
            let holes = lex::string_holes(tokens.text(i));
            tokens::name_in_hole(source, literal, offset, holes, name_at)
        }
        _ => None,
    }
}

/// Callers in Kotlin need not name the declaring class (top-level functions, members called on
/// instances or within the class), so `_qualifier` is ignored.
fn find_calls(source: &str, name: &str, _qualifier: Option<&str>) -> Vec<Span> {
    let tokens = lex(source);
    let mut calls = Vec::new();
    for i in 0..tokens.len() {
        if tokens.ident(i) == Some(name) && tokens.is_open(i + 1, b'(') {
            calls.push(tokens.span(i));
        } else if tokens.kind(i) == Some(TokenKind::Str) {
            calls.extend(tokens::calls_in_literal(
                &tokens,
                i,
                name,
                lex::string_holes,
                |code| tokens::calls(&lex(code), name),
            ));
        }
    }
    calls
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The name at the `|` in `marked`.
    fn name(marked: &str) -> Option<String> {
        let offset = marked.find('|').expect("a cursor mark");
        let source = marked.replacen('|', "", 1);
        name_at(&source, offset).map(|found| found.name)
    }

    #[test]
    fn finds_names_outside_comments_and_strings() {
        assert_eq!(name("external fun |f()"), Some("f".to_string()));
        assert_eq!(name("external fun f|()"), Some("f".to_string()));
        assert_eq!(name("fun `my |name`()"), Some("my name".to_string()));
        assert_eq!(name("val ä|ö = 1"), Some("äö".to_string()));
        assert_eq!(name("// call |f()"), None);
        assert_eq!(name("/* f() /* |g() */ */"), None);
        assert_eq!(name("val s = \"call |f()\""), None);
        assert_eq!(name("f(|)"), None);
        assert_eq!(name("val x = 1|2"), None);
    }

    #[test]
    fn finds_names_in_string_templates() {
        assert_eq!(name("val s = \"${|f()}\""), Some("f".to_string()));
        assert_eq!(
            name("val s = \"a ${x.|g(\"${h()}\")} b\""),
            Some("g".to_string())
        );
        assert_eq!(
            name("val s = \"a ${x.g(\"${|h()}\")} b\""),
            Some("h".to_string())
        );
        assert_eq!(name("val s = \"a ${x.g(\"|${h()}\")} b\""), None);
        assert_eq!(name("val s = \"$|value!\""), Some("value".to_string()));
        assert_eq!(
            name("val s = \"\"\"raw ${|f()}\"\"\""),
            Some("f".to_string())
        );
        assert_eq!(name("val s = \"\\${|f()}\""), None, "escaped");
        assert_eq!(
            name("val s = \"${|f()"),
            Some("f".to_string()),
            "unterminated"
        );
    }

    #[test]
    fn finds_calls_in_code_and_templates() {
        let source =
            "fun f() {\n  g()\n  g ()\n  // g()\n  val s = \"${g()}\"\n  gg()\n  x.g()\n}\n";
        let calls: Vec<&str> = find_calls(source, "g", None)
            .into_iter()
            .map(|span| &source[span])
            .collect();
        assert_eq!(calls, vec!["g", "g", "g", "g"]);
    }
}
