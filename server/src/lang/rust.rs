//! Rust: functions exported under an unmangled C symbol (`#[no_mangle]`, `#[export_name]`) are
//! C symbols other languages link to, like C/C++ function definitions.

use std::path::Path;

use super::{Language, NameAt, NameScope};
use crate::lex::{Builder, Cursor, TokenKind, Tokens, char_literal_length, is_ident_start};
use crate::model::{Abi, Item, Role, ScannedFile, Span, Visibility};

pub(crate) const LANGUAGE: Language = Language {
    name: "Rust",
    zed_languages: &["Rust"],
    extensions: &["rs"],
    abi: Abi::C,
    name_scope: NameScope::Symbol { role: Role::Export },
    scan,
    // Callers in Rust are found by rust-analyzer.
    find_calls: None,
    name_at,
};

/// An identifier (`r#name` without `r#`); strings are not names (an `export_name` string is
/// resolved through the index).
fn name_at(source: &str, offset: usize) -> Option<NameAt> {
    let tokens = lex(source);
    let i = tokens.at(offset)?;
    let name = tokens.ident(i)?;
    // Exported definitions are resolved by their indexed range before this fallback.
    // A Rust function with a body left over here has no linker symbol of this name.
    if tokens.is_ident(i.wrapping_sub(1), "fn") && has_body(&tokens, i + 1) {
        return None;
    }
    Some(NameAt {
        name: name.strip_prefix("r#").unwrap_or(name).to_string(),
    })
}

/// Lexes Rust source.
pub(crate) fn lex(source: &str) -> Tokens<'_> {
    let mut cursor = Cursor::new(source);
    let mut out = Builder::new();
    if cursor.rest().starts_with(b"#!") && !cursor.rest().starts_with(b"#![") {
        cursor.skip_line_comment();
        out.trivia(false);
    }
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
                let newline = cursor.skip_block_comment(true);
                out.trivia(newline);
            }
            b'"' => {
                cursor.skip_quoted(b'"', true);
                out.push(TokenKind::Str, start, cursor.pos());
            }
            b'\'' => match quote_length(cursor.rest()) {
                Some(length) => {
                    cursor.bump(length);
                    out.push(TokenKind::Char, start, cursor.pos());
                }
                // A lifetime or label: the quote is punctuation, the name an identifier.
                None => out.push_char(&mut cursor),
            },
            b'0'..=b'9' => {
                skip_number(&mut cursor);
                out.push(TokenKind::Number, start, cursor.pos());
            }
            _ if cursor.ident(false) => {
                let word = &source[start..cursor.pos()];
                let kind = prefixed(&mut cursor, word).unwrap_or(TokenKind::Ident);
                out.push(kind, start, cursor.pos());
            }
            _ => out.push_char(&mut cursor),
        }
    }
    Tokens::new(source, out.tokens)
}

/// Length of the character literal starting at a `'`, or `None` for a lifetime or label (a quote
/// followed by a character that is not followed by another quote, like `'a` or `'static`).
fn quote_length(rest: &[u8]) -> Option<usize> {
    if rest.get(1) == Some(&b'\\') {
        return char_literal_length(rest);
    }
    let c = first_char(rest.get(1..)?)?;
    let end = 1 + c.len_utf8();
    (c != '\n' && rest.get(end) == Some(&b'\'')).then_some(end + 1)
}

/// The character at the start of `bytes` (which start on a character boundary), decoding at most
/// one character so that lexing stays linear.
fn first_char(bytes: &[u8]) -> Option<char> {
    let bytes = &bytes[..bytes.len().min(4)];
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?,
    };
    text.chars().next()
}

/// If the identifier `word` just lexed is a literal prefix (`b`, `c`, `r`, `br`, `cr`) directly
/// followed by its literal, or `r#` of a raw identifier, skips the rest and returns its kind.
fn prefixed(cursor: &mut Cursor<'_>, word: &str) -> Option<TokenKind> {
    match (word, cursor.peek(0)?) {
        ("b" | "c", b'"') => {
            cursor.skip_quoted(b'"', true);
            Some(TokenKind::Str)
        }
        ("b", b'\'') => {
            let length = char_literal_length(cursor.rest())?;
            cursor.bump(length);
            Some(TokenKind::Char)
        }
        ("r" | "br" | "cr", b'"' | b'#') => {
            let rest = cursor.rest();
            let hashes = rest.iter().take_while(|&&byte| byte == b'#').count();
            if rest.get(hashes) == Some(&b'"') {
                let mut terminator = vec![b'"'];
                terminator.resize(1 + hashes, b'#');
                let body = &rest[hashes + 1..];
                let length = body
                    .windows(terminator.len())
                    .position(|window| window == terminator.as_slice())
                    .map_or(rest.len(), |position| {
                        hashes + 1 + position + terminator.len()
                    });
                cursor.bump(length);
                return Some(TokenKind::Str);
            }
            // `r#name`: a raw identifier.
            if word == "r" && hashes == 1 && first_char(&rest[1..]).is_some_and(is_ident_start) {
                cursor.bump(1);
                cursor.ident(false);
                return Some(TokenKind::Ident);
            }
            None
        }
        _ => None,
    }
}

/// Skips a number: digits, letters (radix prefixes, suffixes such as `u8` or `f32`), `_`, a
/// fraction (`.` followed by a digit) and exponent signs of decimal numbers.
fn skip_number(cursor: &mut Cursor<'_>) {
    let hex = matches!(cursor.rest(), [b'0', b'x' | b'X', ..]);
    cursor.bump(1);
    while let Some(byte) = cursor.peek(0) {
        match byte {
            b'e' | b'E'
                if !hex
                    && matches!(cursor.peek(1), Some(b'+' | b'-'))
                    && cursor.peek(2).is_some_and(|next| next.is_ascii_digit()) =>
            {
                cursor.bump(2);
            }
            b'.' if cursor.peek(1).is_some_and(|next| next.is_ascii_digit()) => cursor.bump(1),
            _ if byte.is_ascii_alphanumeric() || byte == b'_' => cursor.bump(1),
            _ => return,
        }
    }
}

/// Words that may come between a function's attributes and `fn` (`pub` may take a `(…)` and
/// `extern` an ABI string).
const MODIFIERS: &[&str] = &[
    "pub", "const", "async", "unsafe", "safe", "default", "extern",
];

/// Returns the functions with a body that are exported under an unmangled symbol: those with
/// `#[no_mangle]`, `#[ffi_export]` or `#[export_name = "…"]` (also wrapped in `unsafe(…)`). `extern "C"`
/// alone does not export a function, because its symbol is still mangled; declarations in
/// `extern` blocks have no body and are not exports either.
fn scan(_path: &Path, source: &str) -> ScannedFile {
    let tokens = lex(source);
    let mut items = Vec::new();
    // Attributes (token ranges inside `#[…]`) since the last token that was neither an
    // attribute nor a modifier.
    let mut attributes: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if tokens.is_punct(i, "#") {
            let inner = tokens.is_punct(i + 1, "!");
            let open = if inner { i + 2 } else { i + 1 };
            if tokens.is_open(open, b'[')
                && let Some(close) = tokens.partner(open)
            {
                if inner {
                    // Inner attributes belong to the enclosing item.
                    attributes.clear();
                } else {
                    attributes.push((open + 1, close));
                }
                i = close + 1;
                continue;
            }
        }
        match tokens.ident(i) {
            Some(word) if MODIFIERS.contains(&word) => {
                i += 1;
                if word == "pub"
                    && tokens.is_open(i, b'(')
                    && let Some(close) = tokens.partner(i)
                {
                    i = close + 1;
                } else if word == "extern" && tokens.kind(i) == Some(TokenKind::Str) {
                    i += 1;
                }
                continue;
            }
            Some("fn") => {
                let symbol = export_symbol(&tokens, &attributes);
                attributes.clear();
                i += 1;
                if let (Some(symbol), Some(name)) = (symbol, tokens.ident(i))
                    && has_body(&tokens, i + 1)
                {
                    let mut name_span = tokens.span(i);
                    let name = match name.strip_prefix("r#") {
                        Some(raw) => {
                            name_span.start += 2;
                            raw
                        }
                        None => name,
                    };
                    items.push(Item {
                        role: Role::Export,
                        name: name.to_string(),
                        name_span,
                        visibility: Visibility::Public,
                        annotations: Vec::new(),
                        containers: Vec::new(),
                        symbol: Some(
                            symbol
                                .as_ref()
                                .map_or(name, |(symbol, _)| symbol)
                                .to_string(),
                        ),
                        string_spans: symbol.map(|(_, span)| span).into_iter().collect(),
                    });
                }
                continue;
            }
            _ => {}
        }
        attributes.clear();
        i += 1;
    }
    ScannedFile {
        items,
        ..ScannedFile::default()
    }
}

/// Whether `attributes` export the function: `Some(Some((symbol, span)))` for
/// `export_name = "symbol"`, `Some(None)` for `no_mangle` (the symbol is the name), `None` if it
/// is not exported.
fn export_symbol<'s>(
    tokens: &Tokens<'s>,
    attributes: &[(usize, usize)],
) -> Option<Option<(&'s str, Span)>> {
    let mut exported = None;
    for &(mut start, mut end) in attributes {
        if tokens.is_ident(start, "unsafe")
            && tokens.is_open(start + 1, b'(')
            && tokens.partner(start + 1) == Some(end - 1)
        {
            (start, end) = (start + 2, end - 1);
        }
        if (end == start + 1 && matches!(tokens.ident(start), Some("no_mangle" | "ffi_export")))
            || (end == start + 3
                && tokens.is_ident(start, "safer_ffi")
                && tokens.is_punct(start + 1, "::")
                && tokens.is_ident(start + 2, "ffi_export"))
        {
            exported = exported.or(Some(None));
        } else if end == start + 3
            && tokens.is_ident(start, "export_name")
            && tokens.is_punct(start + 1, "=")
            && let Some(symbol) = string_value(tokens.text(start + 2))
        {
            exported = Some(Some((symbol, tokens.subspan(start + 2, symbol))));
        }
    }
    exported
}

/// The value of a plain or raw string literal without escapes.
fn string_value(literal: &str) -> Option<&str> {
    let raw = literal.strip_prefix('r').map(|rest| rest.trim_matches('#'));
    let quoted = raw.unwrap_or(literal);
    let value = quoted.strip_prefix('"')?.strip_suffix('"')?;
    (raw.is_some() || !value.contains('\\')).then_some(value)
}

/// Whether the function whose name ends before token `j` has a body: generic parameters, a
/// parameter list, then a return type and `where` clause up to `{` (not `;`).
fn has_body(tokens: &Tokens<'_>, mut j: usize) -> bool {
    if tokens.is_punct(j, "<") {
        let mut depth = 0;
        while j < tokens.len() {
            if tokens.is_punct(j, "<") {
                depth += 1;
            } else if tokens.is_punct(j, ">") {
                depth -= 1;
                if depth == 0 {
                    j += 1;
                    break;
                }
            } else if tokens.kind(j) == Some(TokenKind::Close) || tokens.is_punct(j, ";") {
                return false;
            } else if tokens.kind(j) == Some(TokenKind::Open) {
                let Some(close) = tokens.partner(j) else {
                    return false;
                };
                j = close;
            }
            j += 1;
        }
    }
    if !tokens.is_open(j, b'(') {
        return false;
    }
    let Some(mut j) = tokens.partner(j).map(|close| close + 1) else {
        return false;
    };
    while j < tokens.len() {
        if tokens.is_open(j, b'{') {
            return true;
        }
        if tokens.is_punct(j, ";") || tokens.kind(j) == Some(TokenKind::Close) {
            return false;
        }
        if tokens.kind(j) == Some(TokenKind::Open) {
            let Some(close) = tokens.partner(j) else {
                return false;
            };
            j = close;
        }
        j += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lex::tests::random_text;

    /// `(kind, text)` of every token.
    fn tokens(source: &str) -> Vec<(TokenKind, &str)> {
        let tokens = lex(source);
        (0..tokens.len())
            .map(|i| (tokens.kind(i).unwrap(), tokens.text(i)))
            .collect()
    }

    use TokenKind::{Char, Ident, Number, Punct, Str};

    /// `(name, symbol)` of every export.
    fn exports(source: &str) -> Vec<(String, String)> {
        scan(Path::new("/lib.rs"), source)
            .items
            .into_iter()
            .map(|item| (item.name, item.symbol.unwrap()))
            .collect()
    }

    fn export(name: &str, symbol: &str) -> (String, String) {
        (name.to_string(), symbol.to_string())
    }

    #[test]
    fn safer_ffi_exports_functions_with_bodies() {
        assert_eq!(
            exports(
                r#"
            #[ffi_export] fn plain() {}
            #[safer_ffi::ffi_export] pub fn qualified() {}
            #[ffi_export] struct Record;
            #[other::ffi_export] fn unrelated() {}
            #[ffi_export] fn prototype();
        "#
            ),
            [export("plain", "plain"), export("qualified", "qualified")]
        );
    }

    #[test]
    fn lexes_lifetimes_labels_and_chars() {
        assert_eq!(
            tokens("'a 'static 'outer: 'a' '\\n' '\\u{1F600}' '😀' b'x' '\\''"),
            vec![
                (Punct, "'"),
                (Ident, "a"),
                (Punct, "'"),
                (Ident, "static"),
                (Punct, "'"),
                (Ident, "outer"),
                (Punct, ":"),
                (Char, "'a'"),
                (Char, "'\\n'"),
                (Char, "'\\u{1F600}'"),
                (Char, "'😀'"),
                (Char, "b'x'"),
                (Char, "'\\''"),
            ]
        );
        // A lifetime in generics does not swallow the following quote-free text.
        assert_eq!(
            tokens("fn f<'a>(x: &'a str)")[2..6],
            [(Punct, "<"), (Punct, "'"), (Ident, "a"), (Punct, ">")]
        );
    }

    #[test]
    fn lexes_strings_raw_strings_and_raw_identifiers() {
        assert_eq!(
            tokens(
                "\"a\\\"{\nb\" b\"x\" c\"y\" r\"z\\\" r#\"q\"{\"# br##\"\"#\"## cr\"w\" r#type rb\"s\""
            ),
            vec![
                (Str, "\"a\\\"{\nb\""),
                (Str, "b\"x\""),
                (Str, "c\"y\""),
                (Str, "r\"z\\\""),
                (Str, "r#\"q\"{\"#"),
                (Str, "br##\"\"#\"##"),
                (Str, "cr\"w\""),
                (Ident, "r#type"),
                (Ident, "rb"),
                (Str, "\"s\""),
            ]
        );
        // Unterminated raw strings extend to the end.
        assert_eq!(tokens("r#\"a\"b }"), vec![(Str, "r#\"a\"b }")]);
    }

    #[test]
    fn lexes_numbers_and_nested_comments() {
        assert_eq!(
            tokens("1u8 1_000i64 1e-3f32 0x1e-3 2.5 1..2 x.0 /* a /* b */ { */ y"),
            vec![
                (Number, "1u8"),
                (Number, "1_000i64"),
                (Number, "1e-3f32"),
                (Number, "0x1e"),
                (Punct, "-"),
                (Number, "3"),
                (Number, "2.5"),
                (Number, "1"),
                (Punct, "."),
                (Punct, "."),
                (Number, "2"),
                (Ident, "x"),
                (Punct, "."),
                (Number, "0"),
                (Ident, "y"),
            ]
        );
    }

    #[test]
    fn finds_exported_functions() {
        let source = r##"
#![allow(unused)]
use std::ffi::c_char;

#[unsafe(no_mangle)]
pub extern "system" fn Java_p_RustBridge_hello<'local>(env: JNIEnv<'local>) {}

/// Doc comment.
#[no_mangle]
#[inline(never)]
pub(crate) unsafe extern "C" fn rust_sym() -> *const c_char { r#"}"#.as_ptr() }

#[export_name = "renamed_sym"]
fn x() {}

#[unsafe(export_name = "unsafe_renamed")]
extern "C" fn y<F: Fn(u8) -> u8>(f: F) -> [u8; 2] where F: Copy { [0; 2] }

#[no_mangle]
pub extern "C" fn r#type() {}
"##;
        assert_eq!(
            exports(source),
            vec![
                export("Java_p_RustBridge_hello", "Java_p_RustBridge_hello"),
                export("rust_sym", "rust_sym"),
                export("x", "renamed_sym"),
                export("y", "unsafe_renamed"),
                export("type", "type"),
            ]
        );
        let items = scan(Path::new("/lib.rs"), source).items;
        let raw = items.last().unwrap();
        assert_eq!(&source[raw.name_span.clone()], "type");
    }

    #[test]
    fn ignores_unexported_and_bodiless_functions() {
        let source = r##"
pub extern "C" fn not_exported() {}
extern "C" {
    #[no_mangle]
    fn imported();
}
#[no_mangle]
static COUNTER: u32 = 0;
fn after_static() {}
#[no_mangle] // comment
/* #[no_mangle] */ pub fn commented() {}
// #[no_mangle] pub extern "C" fn in_comment() {}
const S: &str = "#[no_mangle] fn in_string() {}";
trait T {
    #[no_mangle]
    fn declared(&self);
}
#[cfg_attr(all(), no_mangle)]
fn conditional() {}
type F = fn(u8) -> u8;
"##;
        assert_eq!(exports(source), vec![export("commented", "commented")]);
    }

    #[test]
    fn finds_exports_in_modules_impls_and_bodies() {
        let source = r#"
mod inner {
    #[no_mangle]
    pub extern "C" fn in_module() {}
}
impl S {
    #[no_mangle]
    pub extern "C" fn in_impl() {}
}
fn outer() {
    let label = 'outer: loop { break 'outer; };
    #[no_mangle]
    extern "C" fn in_body() {}
}
"#;
        assert_eq!(
            exports(source),
            vec![
                export("in_module", "in_module"),
                export("in_impl", "in_impl"),
                export("in_body", "in_body"),
            ]
        );
    }

    #[test]
    fn random_input_does_not_panic() {
        for seed in 0..200 {
            let text = random_text(seed, 300);
            let _ = scan(Path::new("/lib.rs"), &text);
        }
        for text in [
            "'",
            "b'",
            "r#",
            "r#\"",
            "br",
            "#[",
            "#![no_mangle",
            "fn",
            "fn f<",
            "'\\",
        ] {
            let _ = scan(Path::new("/lib.rs"), text);
        }
    }
}
