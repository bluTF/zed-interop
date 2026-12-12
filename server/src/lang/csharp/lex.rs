//! The C# lexer: comments, preprocessor directives, every string literal form (regular,
//! verbatim, interpolated with nested holes, raw and interpolated raw), characters and numbers.

use crate::lex::{Builder, Cursor, Token, TokenKind, Tokens, char_literal_length};
use crate::model::Span;

/// How deeply string literals may nest inside interpolation holes before a quote in a hole is
/// taken as an ordinary character (keeps the lexer's recursion bounded on any input).
const MAX_NESTING: u32 = 32;

/// Lexes C# source.
pub(crate) fn lex(source: &str) -> Tokens<'_> {
    Tokens::new(source, tokenize(source))
}

pub(super) fn tokenize(source: &str) -> Vec<Token> {
    let mut cursor = Cursor::new(source);
    let mut out = Builder::new();
    let mut holes = Vec::new();
    // Whether only whitespace and block comments precede the cursor on its line.
    let mut line_start = true;
    while let Some(byte) = cursor.peek(0) {
        let start = cursor.pos();
        match byte {
            b'\n' => {
                cursor.bump(1);
                out.trivia(true);
                line_start = true;
                continue;
            }
            _ if byte.is_ascii_whitespace() => {
                cursor.bump(1);
                out.trivia(false);
                continue;
            }
            b'/' if cursor.peek(1) == Some(b'/') => {
                cursor.skip_line_comment();
                out.trivia(false);
                continue;
            }
            b'/' if cursor.peek(1) == Some(b'*') => {
                let newline = cursor.skip_block_comment(false);
                out.trivia(newline);
                continue;
            }
            // Directives are single lines without continuations; `#region` text may hold
            // anything, such as an apostrophe.
            b'#' if line_start => {
                cursor.skip_line_comment();
                out.push(TokenKind::Directive, start, cursor.pos());
            }
            b'"' | b'@' | b'$' if skip_string(&mut cursor, 0, &mut holes) => {
                holes.clear();
                out.push(TokenKind::Str, start, cursor.pos());
            }
            b'\'' => match char_literal_length(cursor.rest()) {
                Some(length) => {
                    cursor.bump(length);
                    out.push(TokenKind::Char, start, cursor.pos());
                }
                None => out.push_char(&mut cursor),
            },
            b'0'..=b'9' => {
                skip_number(&mut cursor);
                out.push(TokenKind::Number, start, cursor.pos());
            }
            // `.5`, but not the `.2` of a range `1..2`.
            b'.' if cursor.peek(1).is_some_and(|next| next.is_ascii_digit())
                && !source[..start].ends_with('.') =>
            {
                skip_number(&mut cursor);
                out.push(TokenKind::Number, start, cursor.pos());
            }
            // A verbatim identifier (`@class`) is lexed as `@` and the identifier.
            _ if cursor.ident(false) => out.push(TokenKind::Ident, start, cursor.pos()),
            _ => out.push_char(&mut cursor),
        }
        line_start = false;
    }
    out.tokens
}

/// Spans (relative to `literal`) of the expressions in the interpolation holes of a string
/// literal, also of literals nested in holes.
pub(super) fn string_holes(literal: &str) -> Vec<Span> {
    let mut holes = Vec::new();
    skip_string(&mut Cursor::new(literal), 0, &mut holes);
    holes
}

/// Skips a string literal if one starts here: `"…"`, verbatim `@"…"`, interpolated `$"…"`,
/// `$@"…"`/`@$"…"`, raw `"""…"""` and interpolated raw `$$"""…"""`, with an optional `u8`
/// suffix. Returns false, consuming nothing, if the `@` or `$` here does not start a string.
fn skip_string(cursor: &mut Cursor<'_>, nesting: u32, holes: &mut Vec<Span>) -> bool {
    let rest = cursor.rest();
    let count = |from: usize, byte: u8| {
        rest.get(from..)
            .map_or(0, |tail| tail.iter().take_while(|&&b| b == byte).count())
    };
    let mut prefix = count(0, b'$');
    let verbatim = rest.get(prefix) == Some(&b'@');
    if verbatim {
        prefix += 1;
        if prefix == 1 {
            prefix += count(1, b'$');
        }
    }
    if rest.get(prefix) != Some(&b'"') {
        return false;
    }
    let dollars = prefix - usize::from(verbatim);
    let quotes = count(prefix, b'"');
    cursor.bump(prefix);
    if verbatim {
        skip_verbatim(cursor, dollars > 0, nesting, holes);
    } else if quotes >= 3 {
        skip_raw(cursor, quotes, dollars, nesting, holes);
    } else {
        skip_regular(cursor, dollars > 0, nesting, holes);
    }
    // UTF-8 string literal suffix.
    let rest = cursor.rest();
    if (rest.starts_with(b"u8") || rest.starts_with(b"U8"))
        && !rest
            .get(2)
            .is_some_and(|&next| next.is_ascii_alphanumeric() || next == b'_' || next >= 0x80)
    {
        cursor.bump(2);
    }
    true
}

/// A regular string at its opening quote: backslash escapes; it ends after the closing quote
/// or before a line break (unterminated). Holes of interpolated strings may span lines.
fn skip_regular(cursor: &mut Cursor<'_>, interpolated: bool, nesting: u32, holes: &mut Vec<Span>) {
    cursor.bump(1);
    while let Some(byte) = cursor.peek(0) {
        match byte {
            b'\\' => cursor.bump(2),
            b'\n' => return,
            b'"' => {
                cursor.bump(1);
                return;
            }
            b'{' if interpolated => open_hole(cursor, 1, nesting, holes),
            _ => cursor.bump(1),
        }
    }
}

/// A verbatim string at its opening quote: `""` is a quote, backslashes are characters, line
/// breaks are content.
fn skip_verbatim(cursor: &mut Cursor<'_>, interpolated: bool, nesting: u32, holes: &mut Vec<Span>) {
    cursor.bump(1);
    while let Some(byte) = cursor.peek(0) {
        match byte {
            b'"' if cursor.peek(1) == Some(b'"') => cursor.bump(2),
            b'"' => {
                cursor.bump(1);
                return;
            }
            b'{' if interpolated => open_hole(cursor, 1, nesting, holes),
            _ => cursor.bump(1),
        }
    }
}

/// A raw string at its opening run of `quotes` quotes: no escapes; it ends at the first run of
/// at least as many quotes (a longer run belongs to it). With `dollars` dollar signs, a run of
/// at least that many `{` opens a hole (the extra braces before it are content).
fn skip_raw(
    cursor: &mut Cursor<'_>,
    quotes: usize,
    dollars: usize,
    nesting: u32,
    holes: &mut Vec<Span>,
) {
    cursor.bump(quotes);
    while let Some(byte) = cursor.peek(0) {
        let run = cursor
            .rest()
            .iter()
            .take_while(|&&next| next == byte)
            .count();
        match byte {
            b'"' => {
                cursor.bump(run);
                if run >= quotes {
                    return;
                }
            }
            b'{' if dollars > 0 && run >= dollars => {
                cursor.bump(run - 1);
                open_hole(cursor, dollars, nesting, holes);
            }
            b'{' => cursor.bump(run),
            _ => cursor.bump(1),
        }
    }
}

/// At the `{` that opens an interpolation hole (or an escaped `{{` in a non-raw string, which
/// is content): skips the hole and up to `closing` closing braces.
fn open_hole(cursor: &mut Cursor<'_>, closing: usize, nesting: u32, holes: &mut Vec<Span>) {
    if closing == 1 && cursor.peek(1) == Some(b'{') {
        cursor.bump(2);
        return;
    }
    cursor.bump(1);
    let start = cursor.pos();
    let end = skip_hole(cursor, nesting, holes);
    holes.push(start..end);
    for _ in 0..closing {
        if !cursor.eat(b"}") {
            break;
        }
    }
}

/// Skips the expression of an interpolation hole, up to (not including) the `}` that closes
/// it: brackets nest, strings and characters are skipped, and a `:` outside brackets starts a
/// format specifier that runs to the `}`. Returns where the expression ends (before a format
/// specifier).
fn skip_hole(cursor: &mut Cursor<'_>, nesting: u32, holes: &mut Vec<Span>) -> usize {
    let mut depth = 0usize;
    while let Some(byte) = cursor.peek(0) {
        match byte {
            b'(' | b'[' | b'{' => {
                depth += 1;
                cursor.bump(1);
            }
            b')' | b']' => {
                depth = depth.saturating_sub(1);
                cursor.bump(1);
            }
            b'}' if depth == 0 => return cursor.pos(),
            b'}' => {
                depth -= 1;
                cursor.bump(1);
            }
            b':' if cursor.peek(1) == Some(b':') => cursor.bump(2),
            b':' if depth == 0 => {
                let end = cursor.pos();
                while let Some(next) = cursor.peek(0) {
                    if matches!(next, b'}' | b'"' | b'\n') {
                        break;
                    }
                    cursor.bump(1);
                }
                return end;
            }
            b'"' | b'@' | b'$' => {
                if nesting >= MAX_NESTING || !skip_string(cursor, nesting + 1, holes) {
                    cursor.bump(1);
                }
            }
            b'\'' => {
                let length = char_literal_length(cursor.rest()).unwrap_or(1);
                cursor.bump(length);
            }
            b'/' if cursor.peek(1) == Some(b'/') => cursor.skip_line_comment(),
            b'/' if cursor.peek(1) == Some(b'*') => {
                cursor.skip_block_comment(false);
            }
            _ => cursor.bump(1),
        }
    }
    cursor.pos()
}

/// Skips a number: digits, letters (`0x`/`0b` prefixes, hex digits, suffixes such as `UL`,
/// `f` or `m`), `_`, a fraction (`.` followed by a digit) and exponent signs of decimal numbers.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lex::tests::random_text;

    use TokenKind::{Char, Directive, Ident, Number, Punct, Str};

    /// `(kind, text)` of every token.
    fn tokens(source: &str) -> Vec<(TokenKind, &str)> {
        let tokens = lex(source);
        (0..tokens.len())
            .map(|i| (tokens.kind(i).unwrap(), tokens.text(i)))
            .collect()
    }

    /// The texts of the string tokens.
    fn strings(source: &str) -> Vec<&str> {
        tokens(source)
            .into_iter()
            .filter(|(kind, _)| *kind == Str)
            .map(|(_, text)| text)
            .collect()
    }

    #[test]
    fn lexes_comments_and_directives() {
        assert_eq!(
            tokens(
                "// a \"x\n/* b { */ x /// <c>'</c>\n#region Don't \"care\"\n  #if A // c\ny\n#endregion"
            ),
            vec![
                (Ident, "x"),
                (Directive, "#region Don't \"care\""),
                (Directive, "#if A // c"),
                (Ident, "y"),
                (Directive, "#endregion"),
            ]
        );
        // `#` after a token on the same line is punctuation; block comments do not nest.
        assert_eq!(
            tokens("x # y /* /* */ z */"),
            vec![
                (Ident, "x"),
                (Punct, "#"),
                (Ident, "y"),
                (Ident, "z"),
                (Punct, "*"),
                (Punct, "/"),
            ]
        );
    }

    #[test]
    fn lexes_regular_and_verbatim_strings() {
        assert_eq!(
            strings(r#"a("x\"{y" , "", "\\", @"c:\dir\", @"say ""hi"" {", "u"u8, @"""" )"#),
            vec![
                r#""x\"{y""#,
                r#""""#,
                r#""\\""#,
                r#"@"c:\dir\""#,
                r#"@"say ""hi"" {""#,
                r#""u"u8"#,
                r#"@"""""#,
            ]
        );
        // Verbatim strings span lines; regular ones end at a line break.
        assert_eq!(
            tokens("@\"a\nb\" \"c\nd"),
            vec![(Str, "@\"a\nb\""), (Str, "\"c"), (Ident, "d")]
        );
        // `@` before an identifier is a verbatim identifier, `$` alone is punctuation.
        assert_eq!(
            tokens("@class $ x"),
            vec![(Punct, "@"), (Ident, "class"), (Punct, "$"), (Ident, "x")]
        );
    }

    #[test]
    fn lexes_interpolated_strings_with_nested_holes() {
        let source = r#"$"a {b} {{c}} {d("}", '"', $"{e:N2}")} {f,5:x2} {(g ? "h" : "i")}" x"#;
        assert_eq!(
            tokens(source),
            vec![(Str, &source[..source.len() - 2]), (Ident, "x")]
        );
        for source in [
            r#"$@"a ""{b}"" {@"c""}"}" "#,
            r#"@$"a {b} \"#,
            r#"$"{global::X.Y} {new { A = 1 }.A} {x switch { 1 => "}", _ => "{" }}""#,
            "$\"{x // comment }\n}\"",
            "$\"{x /* } \" */}\"",
        ] {
            assert_eq!(strings(source), vec![source.trim_end()], "{source}");
        }
        // A format specifier runs to the closing brace and may hold quote-free text.
        assert_eq!(strings(r#"$"{d:yyyy-MM-dd HH:mm}" x"#).len(), 1);
    }

    #[test]
    fn lexes_raw_strings() {
        for source in [
            r#""""a "" b""""#,
            "\"\"\"\n  {x}\n  \"q\"\n  \"\"\"",
            r#"""""a """ b"""""#,
            r#"$"""{x} {{y}}""""#,
            r#"$$"""{x} {{y}} {{{z}}} "}" """"#,
            r#"$$"""{{"}}" + $"{"}"}"}}""""#,
        ] {
            assert_eq!(strings(source), vec![source], "{source}");
        }
        // Unterminated raw strings extend to the end.
        assert_eq!(tokens(r#""""a "" } x"#), vec![(Str, r#""""a "" } x"#)]);
    }

    #[test]
    fn lexes_characters_and_numbers() {
        assert_eq!(
            tokens(
                r"'a' '\'' '\\' '\u0041' '\U0001F600' '😀' 1_000UL 0x1Fu 0b_1010 1.5e-3f .5m 0x1e-3 1..2"
            ),
            vec![
                (Char, "'a'"),
                (Char, r"'\''"),
                (Char, r"'\\'"),
                (Char, r"'\u0041'"),
                (Char, r"'\U0001F600'"),
                (Char, "'😀'"),
                (Number, "1_000UL"),
                (Number, "0x1Fu"),
                (Number, "0b_1010"),
                (Number, "1.5e-3f"),
                (Number, ".5m"),
                (Number, "0x1e"),
                (Punct, "-"),
                (Number, "3"),
                (Number, "1"),
                (Punct, "."),
                (Punct, "."),
                (Number, "2"),
            ]
        );
    }

    #[test]
    fn random_input_does_not_panic() {
        for seed in 0..200 {
            let text = random_text(seed, 400);
            let tokens = lex(&text);
            for i in 0..tokens.len() {
                assert!(!tokens.text(i).is_empty());
            }
        }
        let deep = "$\"{".repeat(10_000);
        let _ = lex(&deep);
        for text in [
            "@",
            "$",
            "$@",
            "@$",
            "\"",
            "\"\"\"",
            "$$\"\"\"{{",
            "$\"{",
            "$\"{'",
            "@\"",
            "'",
            "#",
            "$\"{:",
            "\"\\",
        ] {
            let _ = lex(text);
        }
    }
}
