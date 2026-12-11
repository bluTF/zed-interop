//! The Kotlin lexer: nested comments, backtick identifiers, and strings whose `${…}` templates
//! may contain braces and nested strings (a template is part of its string token).

use super::super::jvm;
use crate::lex::{self, Builder, Cursor, TokenKind, Tokens};
use crate::model::Span;

/// Lexes Kotlin source. String templates are part of their string token.
pub(crate) fn lex(source: &str) -> Tokens<'_> {
    let mut cursor = Cursor::new(source);
    let mut out = Builder::new();
    if cursor.rest().starts_with(b"#!") {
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
                cursor.bump(string_length(cursor.rest(), None));
                out.push(TokenKind::Str, start, cursor.pos());
            }
            b'\'' => match lex::char_literal_length(cursor.rest()) {
                Some(length) => {
                    cursor.bump(length);
                    out.push(TokenKind::Char, start, cursor.pos());
                }
                None => out.push_char(&mut cursor),
            },
            b'`' => match cursor.rest()[1..]
                .iter()
                .position(|&byte| byte == b'`' || byte == b'\n')
                .filter(|&position| cursor.rest()[1 + position] == b'`')
            {
                Some(position) => {
                    cursor.bump(position + 2);
                    out.push(TokenKind::Ident, start, cursor.pos());
                }
                None => out.push_char(&mut cursor),
            },
            b'0'..=b'9' => {
                jvm::skip_number(&mut cursor);
                out.push(TokenKind::Number, start, cursor.pos());
            }
            // `.5` is a number, but not the `.2` of the range `1..2`.
            b'.' if cursor.peek(1).is_some_and(|next| next.is_ascii_digit())
                && !source[..start].ends_with('.') =>
            {
                jvm::skip_number(&mut cursor);
                out.push(TokenKind::Number, start, cursor.pos());
            }
            _ if cursor.ident(false) => out.push(TokenKind::Ident, start, cursor.pos()),
            _ => out.push_char(&mut cursor),
        }
    }
    Tokens::new(source, out.tokens)
}

/// What a string literal scan is inside of.
enum Context {
    /// `"…"`: escapes; ends at the closing quote or before a line break.
    Plain,
    /// `"""…"""`: no escapes; quotes directly after the closing delimiter belong to it.
    Raw,
    /// `${…}`: nested braces and strings, ends at the matching `}`; its code starts at `start`.
    Template { depth: u32, start: usize },
}

/// Spans (relative to `literal`) of the code in the templates of a string literal: the
/// expressions of `${…}` (also in nested literals) and the names of `$name`.
pub(super) fn string_holes(literal: &str) -> Vec<Span> {
    let mut holes = Vec::new();
    string_length(literal.as_bytes(), Some(&mut holes));
    holes
}

/// Length of the string literal starting at the quote `rest[0]`, including `${…}` templates
/// with nested braces and strings. Unterminated raw strings and templates extend to the end.
/// Iterative, so deeply nested templates cannot overflow the stack. With `holes`, records the
/// code in templates (see `string_holes`).
fn string_length(rest: &[u8], mut holes: Option<&mut Vec<Span>>) -> usize {
    // The name of a `$name` template at `index`, as recorded by `string_holes`.
    let simple_template = |index: usize| {
        let start = index + 1;
        let starts_name = rest
            .get(start)
            .is_some_and(|&byte| byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80);
        starts_name.then(|| {
            let length = rest[start..]
                .iter()
                .take_while(|&&byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80)
                .count();
            start..start + length
        })
    };
    fn open(rest: &[u8], index: usize, stack: &mut Vec<Context>) -> usize {
        if rest[index..].starts_with(b"\"\"\"") {
            stack.push(Context::Raw);
            index + 3
        } else {
            stack.push(Context::Plain);
            index + 1
        }
    }
    let mut stack = Vec::new();
    let mut index = open(rest, 0, &mut stack);
    while let Some(context) = stack.last_mut() {
        let Some(&byte) = rest.get(index) else {
            // Unterminated templates extend to the end.
            if let Some(holes) = holes {
                for context in &stack {
                    if let Context::Template { start, .. } = context {
                        holes.push(*start..rest.len());
                    }
                }
            }
            return rest.len();
        };
        let template = byte == b'$' && rest.get(index + 1) == Some(&b'{');
        match context {
            Context::Plain | Context::Raw if template => {
                stack.push(Context::Template {
                    depth: 1,
                    start: index + 2,
                });
                index += 2;
            }
            Context::Plain | Context::Raw if byte == b'$' => {
                if let Some(holes) = holes.as_deref_mut() {
                    holes.extend(simple_template(index));
                }
                index += 1;
            }
            Context::Plain => match byte {
                b'\\' => index += 2,
                b'"' => {
                    stack.pop();
                    index += 1;
                }
                b'\n' => {
                    stack.pop();
                }
                _ => index += 1,
            },
            Context::Raw => {
                if rest[index..].starts_with(b"\"\"\"") {
                    index += 3;
                    while rest.get(index) == Some(&b'"') {
                        index += 1;
                    }
                    stack.pop();
                } else {
                    index += 1;
                }
            }
            Context::Template { depth, start } => match byte {
                b'{' => {
                    *depth += 1;
                    index += 1;
                }
                b'}' => {
                    *depth -= 1;
                    if *depth == 0 {
                        if let Some(holes) = holes.as_deref_mut() {
                            holes.push(*start..index);
                        }
                        stack.pop();
                    }
                    index += 1;
                }
                b'"' => index = open(rest, index, &mut stack),
                _ => index += 1,
            },
        }
    }
    index.min(rest.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(source: &str) -> Vec<(TokenKind, &str)> {
        let tokens = lex(source);
        (0..tokens.len())
            .map(|i| (tokens.kind(i).unwrap(), tokens.text(i)))
            .collect()
    }

    use TokenKind::{Char, Ident, Number, Punct, Str};

    #[test]
    fn lexes_templates_and_raw_strings() {
        assert_eq!(
            tokens("x(\"a${f(\"}\")}b\") \"\"\"r{\n\"\"\" y"),
            vec![
                (Ident, "x"),
                (TokenKind::Open, "("),
                (Str, "\"a${f(\"}\")}b\""),
                (TokenKind::Close, ")"),
                (Str, "\"\"\"r{\n\"\"\""),
                (Ident, "y"),
            ]
        );
        assert_eq!(
            tokens("\"${ \"{\" }\" z"),
            vec![(Str, "\"${ \"{\" }\""), (Ident, "z")]
        );
        assert_eq!(
            tokens("\"\"\" \" \"\" { ${a + \"}\"} \"\"\" w"),
            vec![(Str, "\"\"\" \" \"\" { ${a + \"}\"} \"\"\""), (Ident, "w")]
        );
        assert_eq!(
            tokens("\"\"\"\"x\"\"\"\" v"),
            vec![(Str, "\"\"\"\"x\"\"\"\""), (Ident, "v")]
        );
        assert_eq!(
            tokens("\"open $x\ny"),
            vec![(Str, "\"open $x"), (Ident, "y")]
        );
    }

    #[test]
    fn hides_comments_and_literals() {
        assert_eq!(
            tokens("/* a /* b */ c */ d // e\n'{' '\\n' '\\u007B' '\\''"),
            vec![
                (Ident, "d"),
                (Char, "'{'"),
                (Char, "'\\n'"),
                (Char, "'\\u007B'"),
                (Char, "'\\''"),
            ]
        );
        assert_eq!(tokens("#!/usr/bin/env kotlin\nx"), vec![(Ident, "x")]);
    }

    #[test]
    fn lexes_identifiers_labels_and_annotations() {
        let lexed = lex("`a b` loop@ this@Outer @file:JvmName(\"x\") 1_000L 0x1Fu 1..2");
        assert_eq!(lexed.ident(0), Some("a b"));
        assert_eq!(
            tokens("loop@ this@Outer @file:JvmName(\"x\") 1_000L 0x1Fu 1..2"),
            vec![
                (Ident, "loop"),
                (Punct, "@"),
                (Ident, "this"),
                (Punct, "@"),
                (Ident, "Outer"),
                (Punct, "@"),
                (Ident, "file"),
                (Punct, ":"),
                (Ident, "JvmName"),
                (TokenKind::Open, "("),
                (Str, "\"x\""),
                (TokenKind::Close, ")"),
                (Number, "1_000L"),
                (Number, "0x1Fu"),
                (Number, "1"),
                (Punct, "."),
                (Punct, "."),
                (Number, "2"),
            ]
        );
    }
}
