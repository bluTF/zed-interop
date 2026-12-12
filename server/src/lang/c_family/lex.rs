//! The C, C++, Objective-C and CUDA lexer: preprocessor directives (with continuations),
//! prefixed and raw string literals, character literals and pp-numbers with digit separators.

use crate::lex::{Builder, Cursor, Token, TokenKind, Tokens, char_literal_length};

/// Encoding prefixes of string and character literals.
const PREFIXES: &[&str] = &["u8", "u", "U", "L"];
/// Prefixes of raw string literals (`R"delimiter(…)delimiter"`).
const RAW_PREFIXES: &[&str] = &["R", "u8R", "uR", "UR", "LR"];
/// Longest raw string delimiter.
const MAX_DELIMITER: usize = 16;

/// Lexes C, C++, Objective-C or CUDA source.
pub(crate) fn lex(source: &str) -> Tokens<'_> {
    Tokens::new(source, tokenize(source))
}

pub(super) fn tokenize(source: &str) -> Vec<Token> {
    let mut cursor = Cursor::new(source);
    let mut out = Builder::new();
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
            b'#' if line_start => {
                skip_directive(&mut cursor);
                out.push(TokenKind::Directive, start, cursor.pos());
            }
            b'"' => {
                cursor.skip_quoted(b'"', false);
                out.push(TokenKind::Str, start, cursor.pos());
            }
            b'\'' => {
                // A quote directly after an identifier or number is not a character literal
                // (digit separators are part of numbers; prefixed literals are lexed with
                // their prefix).
                let after_word = out.adjacent(start).is_some_and(|token| {
                    matches!(token.kind, TokenKind::Ident | TokenKind::Number)
                });
                match char_literal_length(cursor.rest()) {
                    Some(length) if !after_word => {
                        cursor.bump(length);
                        out.push(TokenKind::Char, start, cursor.pos());
                    }
                    _ => out.push_char(&mut cursor),
                }
            }
            b'0'..=b'9' => {
                skip_number(&mut cursor);
                out.push(TokenKind::Number, start, cursor.pos());
            }
            b'.' if cursor.peek(1).is_some_and(|next| next.is_ascii_digit()) => {
                skip_number(&mut cursor);
                out.push(TokenKind::Number, start, cursor.pos());
            }
            _ if cursor.ident(false) => {
                let word = &source[start..cursor.pos()];
                let kind = prefixed_literal(&mut cursor, word).unwrap_or(TokenKind::Ident);
                out.push(kind, start, cursor.pos());
            }
            _ => out.push_char(&mut cursor),
        }
        line_start = false;
    }
    out.tokens
}

/// Skips a preprocessor directive to the end of its line, following `\`-newline continuations.
fn skip_directive(cursor: &mut Cursor<'_>) {
    while let Some(byte) = cursor.peek(0) {
        match byte {
            b'\n' => return,
            b'\\' if cursor.peek(1) == Some(b'\n') => cursor.bump(2),
            b'\\' if cursor.peek(1) == Some(b'\r') && cursor.peek(2) == Some(b'\n') => {
                cursor.bump(3);
            }
            _ => {
                cursor.bump_char();
            }
        }
    }
}

/// If the identifier `word` just lexed is a literal prefix directly followed by its quote,
/// skips the literal and returns its kind.
fn prefixed_literal(cursor: &mut Cursor<'_>, word: &str) -> Option<TokenKind> {
    match cursor.peek(0)? {
        b'"' if RAW_PREFIXES.contains(&word) => {
            let length = raw_string_length(cursor.rest())?;
            cursor.bump(length);
            Some(TokenKind::Str)
        }
        b'"' if PREFIXES.contains(&word) => {
            cursor.skip_quoted(b'"', false);
            Some(TokenKind::Str)
        }
        b'\'' if PREFIXES.contains(&word) => {
            let length = char_literal_length(cursor.rest())?;
            cursor.bump(length);
            Some(TokenKind::Char)
        }
        _ => None,
    }
}

/// Length of a raw string body `"delimiter( … )delimiter"` starting at its quote, or `None` if
/// no `(` follows within the delimiter length (then it is an ordinary string). Unterminated raw
/// strings extend to the end.
fn raw_string_length(rest: &[u8]) -> Option<usize> {
    let open = 1 + rest[1..]
        .iter()
        .take(MAX_DELIMITER + 1)
        .position(|&byte| byte == b'(')?;
    let mut terminator = vec![b')'];
    terminator.extend_from_slice(&rest[1..open]);
    terminator.push(b'"');
    let length = rest[open + 1..]
        .windows(terminator.len())
        .position(|window| window == terminator.as_slice())
        .map_or(rest.len(), |position| {
            open + 1 + position + terminator.len()
        });
    Some(length)
}

/// Skips a preprocessing number: digits, letters, `_`, `.`, exponent signs and digit
/// separators (`'` followed by an alphanumeric).
fn skip_number(cursor: &mut Cursor<'_>) {
    cursor.bump(1);
    while let Some(byte) = cursor.peek(0) {
        match byte {
            b'e' | b'E' | b'p' | b'P' if matches!(cursor.peek(1), Some(b'+' | b'-')) => {
                cursor.bump(2);
            }
            b'\''
                if cursor
                    .peek(1)
                    .is_some_and(|next| next.is_ascii_alphanumeric()) =>
            {
                cursor.bump(2);
            }
            _ if byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.' => cursor.bump(1),
            _ => return,
        }
    }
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

    fn kinds_of(source: &str, kind: TokenKind) -> Vec<&str> {
        tokens(source)
            .into_iter()
            .filter(|(k, _)| *k == kind)
            .map(|(_, text)| text)
            .collect()
    }

    use TokenKind::{Char, Close, Directive, Ident, Number, Open, Punct, Str};

    #[test]
    fn lexes_directives_with_continuations() {
        let source = "#include <a{b>\n#define F(x) { x }\n#define G \\\n  { y }\nint z;";
        assert_eq!(
            tokens(source),
            vec![
                (Directive, "#include <a{b>"),
                (Directive, "#define F(x) { x }"),
                (Directive, "#define G \\\n  { y }"),
                (Ident, "int"),
                (Ident, "z"),
                (Punct, ";"),
            ]
        );
        assert_eq!(
            kinds_of("#define A \\\r\n { b }\nc", Directive),
            vec!["#define A \\\r\n { b }"]
        );
    }

    #[test]
    fn a_block_comment_before_a_directive_counts_as_whitespace() {
        let source = "  /* c */ #define SKIKO_EXPORT extern \"C\"\nx # y";
        assert_eq!(
            tokens(source),
            vec![
                (Directive, "#define SKIKO_EXPORT extern \"C\""),
                (Ident, "x"),
                (Punct, "#"),
                (Ident, "y"),
            ]
        );
    }

    #[test]
    fn lexes_raw_strings() {
        assert_eq!(kinds_of("R\"x()\")x\" f", Str), vec!["R\"x()\")x\""]);
        assert_eq!(
            tokens("u8R\"(a{)\" LR\"d(})\")d\" R\"no delimiter within 17 bytes(\""),
            vec![
                (Str, "u8R\"(a{)\""),
                (Str, "LR\"d(})\")d\""),
                (Ident, "R"),
                (Str, "\"no delimiter within 17 bytes(\""),
            ]
        );
        assert_eq!(
            kinds_of("R\"(unterminated { ", Str),
            vec!["R\"(unterminated { "]
        );
        // Only exact raw prefixes start raw strings.
        assert_eq!(kinds_of("XR\"(a)\"", Str), vec!["\"(a)\""]);
    }

    #[test]
    fn lexes_strings_and_comments() {
        assert_eq!(
            tokens("\"// /* {\" /* \" */ x // \"\n'\"' '\\\\' '\\'' '\\n' '\\x41'"),
            vec![
                (Str, "\"// /* {\""),
                (Ident, "x"),
                (Char, "'\"'"),
                (Char, "'\\\\'"),
                (Char, "'\\''"),
                (Char, "'\\n'"),
                (Char, "'\\x41'"),
            ]
        );
        assert_eq!(
            tokens("u8\"a\" L'(' U'x' @\"objc\""),
            vec![
                (Str, "u8\"a\""),
                (Char, "L'('"),
                (Char, "U'x'"),
                (Punct, "@"),
                (Str, "\"objc\""),
            ]
        );
    }

    #[test]
    fn unterminated_literals_end_at_the_line_or_file_end() {
        assert_eq!(
            tokens("\"open {\nx /* open {"),
            vec![(Str, "\"open {"), (Ident, "x")]
        );
        let lexed = lex("a /* b\n c");
        assert_eq!(lexed.len(), 1);
    }

    #[test]
    fn lexes_numbers_with_digit_separators() {
        assert_eq!(
            tokens("1'000'000 0x1'FFu 1.5e+3f .5 x'a' 1'"),
            vec![
                (Number, "1'000'000"),
                (Number, "0x1'FFu"),
                (Number, "1.5e+3f"),
                (Number, ".5"),
                (Ident, "x"),
                (Punct, "'"),
                (Ident, "a"),
                (Punct, "'"),
                (Number, "1"),
                (Punct, "'"),
            ]
        );
    }

    #[test]
    fn lexes_identifiers_and_operators() {
        assert_eq!(
            tokens("äb_1 a->b A::B ( ] }"),
            vec![
                (Ident, "äb_1"),
                (Ident, "a"),
                (Punct, "->"),
                (Ident, "b"),
                (Ident, "A"),
                (Punct, "::"),
                (Ident, "B"),
                (Open, "("),
                (Close, "]"),
                (Close, "}"),
            ]
        );
    }

    #[test]
    fn a_lone_quote_is_punctuation() {
        assert_eq!(
            tokens("' this is no character literal"),
            vec![
                (Punct, "'"),
                (Ident, "this"),
                (Ident, "is"),
                (Ident, "no"),
                (Ident, "character"),
                (Ident, "literal"),
            ]
        );
    }

    #[test]
    fn random_input_does_not_panic() {
        for seed in 1..50 {
            let _ = lex(&random_text(seed, 2000));
        }
    }
}
