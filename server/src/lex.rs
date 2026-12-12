//! The token model shared by the hand-written language frontends: a token list with a bracket
//! partner table, a byte cursor for writing lexers, and the generic call-site search.
//!
//! Lexers are total: every input produces tokens and scanning never stops at an error.
//! Comments and whitespace are not tokens; they only set flags on the following token.

use memchr::memmem;

use crate::model::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenKind {
    /// Identifier or keyword (keywords are compared by text).
    Ident,
    Number,
    /// String literal of any form, including prefixes, raw strings and templates. The token
    /// spans the whole literal.
    Str,
    Char,
    /// Operator or punctuation: `::` and `->` as one token, everything else one character.
    Punct,
    /// `(`, `[` or `{`.
    Open,
    /// `)`, `]` or `}`.
    Close,
    /// Preprocessor directive line, including `\`-newline continuations.
    Directive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Token {
    pub(crate) kind: TokenKind,
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) flags: u8,
}

/// A line break (in whitespace or comments) precedes the token.
pub(crate) const NEWLINE_BEFORE: u8 = 1;
/// Whitespace or a comment precedes the token.
pub(crate) const SPACE_BEFORE: u8 = 2;

const UNMATCHED: u32 = u32::MAX;

pub(crate) struct Tokens<'s> {
    source: &'s str,
    tokens: Vec<Token>,
    /// For Open/Close tokens: index of the matching bracket, or `UNMATCHED`.
    partner: Vec<u32>,
}

impl<'s> Tokens<'s> {
    /// Wraps the tokens of `source` and matches their brackets.
    pub(crate) fn new(source: &'s str, tokens: Vec<Token>) -> Self {
        let partner = match_brackets(source.as_bytes(), &tokens);
        Self {
            source,
            tokens,
            partner,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.tokens.len()
    }

    pub(crate) fn kind(&self, i: usize) -> Option<TokenKind> {
        self.tokens.get(i).map(|token| token.kind)
    }

    /// Raw token text (empty past the end).
    pub(crate) fn text(&self, i: usize) -> &'s str {
        self.tokens.get(i).map_or("", |token| {
            &self.source[token.start as usize..token.end as usize]
        })
    }

    /// Identifier text, with the backticks of a quoted identifier stripped.
    pub(crate) fn ident(&self, i: usize) -> Option<&'s str> {
        if self.kind(i)? != TokenKind::Ident {
            return None;
        }
        let text = self.text(i);
        Some(
            text.strip_prefix('`')
                .and_then(|inner| inner.strip_suffix('`'))
                .unwrap_or(text),
        )
    }

    pub(crate) fn is_ident(&self, i: usize, text: &str) -> bool {
        self.kind(i) == Some(TokenKind::Ident) && self.text(i) == text
    }

    pub(crate) fn is_punct(&self, i: usize, text: &str) -> bool {
        self.kind(i) == Some(TokenKind::Punct) && self.text(i) == text
    }

    pub(crate) fn is_open(&self, i: usize, bracket: u8) -> bool {
        self.kind(i) == Some(TokenKind::Open) && self.text(i).as_bytes()[0] == bracket
    }

    pub(crate) fn is_close(&self, i: usize, bracket: u8) -> bool {
        self.kind(i) == Some(TokenKind::Close) && self.text(i).as_bytes()[0] == bracket
    }

    /// The matching bracket of an Open or Close token, if it has one.
    pub(crate) fn partner(&self, i: usize) -> Option<usize> {
        let partner = *self.partner.get(i)?;
        (partner != UNMATCHED).then_some(partner as usize)
    }

    pub(crate) fn span(&self, i: usize) -> Span {
        let token = self.tokens[i];
        token.start as usize..token.end as usize
    }

    /// The token a cursor at byte `offset` is on: the token containing it, or the identifier
    /// ending exactly there (a cursor after the last character of a name, as in `name|(`).
    /// `None` in whitespace and comments.
    pub(crate) fn at(&self, offset: usize) -> Option<usize> {
        let starting = self
            .tokens
            .partition_point(|token| token.start as usize <= offset);
        let last = starting.checked_sub(1)?;
        let ends_here = |i: usize| {
            self.tokens[i].end as usize == offset && self.kind(i) == Some(TokenKind::Ident)
        };
        if offset < self.tokens[last].end as usize {
            let before = last.checked_sub(1).filter(|&before| ends_here(before));
            return match before {
                Some(before) if self.kind(last) != Some(TokenKind::Ident) => Some(before),
                _ => Some(last),
            };
        }
        ends_here(last).then_some(last)
    }

    /// The span of `part`, which must be a slice of the text of token `i` (such as the value
    /// of a string literal).
    pub(crate) fn subspan(&self, i: usize, part: &str) -> Span {
        let text = self.text(i);
        let offset = (part.as_ptr() as usize).wrapping_sub(text.as_ptr() as usize);
        assert!(
            offset <= text.len() && part.len() <= text.len() - offset,
            "not a slice of the token"
        );
        let start = self.tokens[i].start as usize + offset;
        start..start + part.len()
    }

    pub(crate) fn has_flag(&self, i: usize, flag: u8) -> bool {
        self.tokens
            .get(i)
            .is_some_and(|token| token.flags & flag != 0)
    }

    /// Handle directives separately before matching brackets, so scanners can
    /// see through preprocessor branches without building the partner table twice.
    pub(crate) fn without_directives(
        source: &'s str,
        mut tokens: Vec<Token>,
        mut directive: impl FnMut(usize, &'s str),
    ) -> Self {
        tokens.retain(|token| {
            if token.kind != TokenKind::Directive {
                return true;
            }
            let start = token.start as usize;
            directive(start, &source[start..token.end as usize]);
            false
        });
        Self::new(source, tokens)
    }
}

/// Stack-based bracket matching with recovery, so that a broken construct cannot escape the
/// enclosing brace pair:
///
/// - `)` / `]` pair with the top of the stack if it is the same kind; else with the nearest
///   opener of that kind above the nearest `{` (openers above it stay unmatched); else they are
///   stray and the stack is unchanged.
/// - `}` pairs with the nearest `{` (parentheses and brackets above it stay unmatched); without
///   a `{` on the stack it is stray.
/// - Openers left at the end are unmatched.
fn match_brackets(source: &[u8], tokens: &[Token]) -> Vec<u32> {
    let mut partner = vec![UNMATCHED; tokens.len()];
    let mut stack: Vec<(u8, u32)> = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let bracket = source[token.start as usize];
        match token.kind {
            TokenKind::Open => stack.push((bracket, index as u32)),
            TokenKind::Close => {
                let opener = match bracket {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                let found = stack
                    .iter()
                    .rposition(|&(open, _)| open == opener || (opener != b'{' && open == b'{'))
                    .filter(|&position| stack[position].0 == opener);
                if let Some(position) = found {
                    let (_, open) = stack[position];
                    stack.truncate(position);
                    partner[index] = open;
                    partner[open as usize] = index as u32;
                }
            }
            _ => {}
        }
    }
    partner
}

/// Spans of identifier tokens equal to `name` that are directly followed by `(` (comments and
/// whitespace in between are allowed).
pub(crate) fn calls(tokens: &Tokens<'_>, name: &str) -> Vec<Span> {
    (0..tokens.len())
        .filter(|&i| tokens.ident(i) == Some(name) && tokens.is_open(i + 1, b'('))
        .map(|i| tokens.span(i))
        .collect()
}

/// Search each interpolation expression as code and translate its spans back to the file.
/// Both lexers report nested holes too, so the callback only scans top-level tokens.
pub(crate) fn calls_in_literal(
    tokens: &Tokens<'_>,
    i: usize,
    name: &str,
    holes: fn(&str) -> Vec<Span>,
    search: impl Fn(&str) -> Vec<Span>,
) -> Vec<Span> {
    let literal = tokens.text(i);
    let mut calls = Vec::new();
    if literal.contains('$') && literal.contains(name) {
        for hole in holes(literal) {
            let Some(code) = literal.get(hole.clone()) else {
                continue;
            };
            let start = tokens.span(i).start + hole.start;
            calls.extend(
                search(code)
                    .into_iter()
                    .map(|span| start + span.start..start + span.end),
            );
        }
        calls.sort_unstable_by_key(|span| span.start);
    }
    calls
}

/// For a cursor at `offset` in the string literal at `literal` (a span of `source`): `name_at`
/// applied to the innermost code hole of the literal that contains the cursor (`holes` are
/// relative to the literal, such as the expressions of interpolations), or `None` if the cursor
/// is not in one.
pub(crate) fn name_in_hole<T>(
    source: &str,
    literal: Span,
    offset: usize,
    holes: Vec<Span>,
    name_at: impl Fn(&str, usize) -> Option<T>,
) -> Option<T> {
    let relative = offset.checked_sub(literal.start)?;
    let hole = holes
        .into_iter()
        .filter(|hole| hole.start <= relative && relative <= hole.end)
        .min_by_key(|hole| hole.len())?;
    let code = source.get(literal.start + hole.start..literal.start + hole.end)?;
    name_at(code, relative - hole.start)
}

/// Whether `word` occurs in `source` as a whole identifier (not preceded or followed by an
/// identifier character). A cheap, conservative prefilter for call searches: comments and
/// literals are not excluded.
pub(crate) fn contains_word(source: &str, word: &str) -> bool {
    !word.is_empty()
        && memmem::find_iter(source.as_bytes(), word).any(|start| {
            // A match of a whole UTF-8 word starts and ends on character boundaries.
            let before = source[..start].chars().next_back();
            let after = source[start + word.len()..].chars().next();
            !before.is_some_and(|c| is_ident_continue(c) || c == '$')
                && !after.is_some_and(|c| is_ident_continue(c) || c == '$')
        })
}

/// How far a character literal may extend before a `'` is taken for something else.
const MAX_CHAR_LITERAL: usize = 12;

/// Length of a character literal starting at its quote: up to the closing quote, or to a line
/// break; `None` if neither comes within a few bytes (then the quote is something else, such as
/// a stray apostrophe).
pub(crate) fn char_literal_length(rest: &[u8]) -> Option<usize> {
    let mut index = 1;
    while index < rest.len() && index <= MAX_CHAR_LITERAL {
        match rest[index] {
            b'\\' => index += 2,
            b'\'' => return Some(index + 1),
            b'\n' => return Some(index),
            _ => index += 1,
        }
    }
    None
}

/// Whether `c` can start an identifier (`_`, ASCII letters, non-ASCII letters).
pub(crate) fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_ascii_alphabetic() || (!c.is_ascii() && c.is_alphabetic())
}

/// Whether `c` can continue an identifier (`_`, ASCII alphanumerics, non-ASCII alphanumerics).
pub(crate) fn is_ident_continue(c: char) -> bool {
    c == '_' || c.is_ascii_alphanumeric() || (!c.is_ascii() && c.is_alphanumeric())
}

/// Byte cursor used by the hand-written lexers. Positions are byte offsets and only ever stop
/// on character boundaries (multi-byte characters are consumed whole, and quote and line break
/// bytes never occur inside them).
pub(crate) struct Cursor<'s> {
    source: &'s str,
    pos: usize,
}

impl<'s> Cursor<'s> {
    pub(crate) fn new(source: &'s str) -> Self {
        Self { source, pos: 0 }
    }

    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    pub(crate) fn is_eof(&self) -> bool {
        self.pos >= self.source.len()
    }

    /// The byte `n` bytes ahead.
    pub(crate) fn peek(&self, n: usize) -> Option<u8> {
        self.source.as_bytes().get(self.pos + n).copied()
    }

    pub(crate) fn peek_char(&self) -> Option<char> {
        self.source[self.pos..].chars().next()
    }

    pub(crate) fn rest(&self) -> &'s [u8] {
        &self.source.as_bytes()[self.pos..]
    }

    /// Advances `n` bytes (never past the end). Only for ASCII bytes already peeked.
    pub(crate) fn bump(&mut self, n: usize) {
        self.pos = (self.pos + n).min(self.source.len());
    }

    /// Advances over one whole character.
    pub(crate) fn bump_char(&mut self) -> Option<char> {
        let c = self.peek_char()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    /// Advances over `text` if the input continues with it.
    pub(crate) fn eat(&mut self, text: &[u8]) -> bool {
        if self.rest().starts_with(text) {
            self.pos += text.len();
            true
        } else {
            false
        }
    }

    /// Skips a `//` comment up to (not including) the line break.
    pub(crate) fn skip_line_comment(&mut self) {
        self.pos = self.source[self.pos..]
            .find('\n')
            .map_or(self.source.len(), |end| self.pos + end);
    }

    /// Skips a `/* … */` comment (nested ones if `nested`), or to the end if unterminated.
    /// Returns whether it contains a line break.
    pub(crate) fn skip_block_comment(&mut self, nested: bool) -> bool {
        let start = self.pos;
        self.bump(2);
        if !nested {
            self.pos = memmem::find(self.rest(), b"*/")
                .map_or(self.source.len(), |end| self.pos + end + 2);
        } else {
            let mut depth = 1;
            while !self.is_eof() {
                if self.eat(b"*/") {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                } else if self.eat(b"/*") {
                    depth += 1;
                } else {
                    // Only `*` and `/` can start a delimiter.
                    self.pos += 1 + self.rest()[1..]
                        .iter()
                        .position(|&byte| byte == b'*' || byte == b'/')
                        .unwrap_or(self.rest().len() - 1);
                }
            }
        }
        self.source.as_bytes()[start..self.pos].contains(&b'\n')
    }

    /// Skips a quoted literal starting at its opening `quote`, with backslash escapes. It ends
    /// after the closing quote, before a line break unless `multiline`, or at the end.
    pub(crate) fn skip_quoted(&mut self, quote: u8, multiline: bool) {
        self.bump(1);
        while let Some(byte) = self.peek(0) {
            match byte {
                b'\\' => self.bump(2),
                b'\n' if !multiline => return,
                _ if byte == quote => {
                    self.bump(1);
                    return;
                }
                _ => self.bump(1),
            }
        }
    }

    /// Skips an identifier if one starts here (`$` is an identifier character if `dollar`).
    pub(crate) fn ident(&mut self, dollar: bool) -> bool {
        match self.peek_char() {
            Some(c) if is_ident_start(c) || (dollar && c == '$') => {}
            _ => return false,
        }
        loop {
            // Runs of ASCII bytes are classified directly; only other characters are decoded.
            self.pos += self
                .rest()
                .iter()
                .take_while(|&&byte| {
                    byte.is_ascii_alphanumeric() || byte == b'_' || (dollar && byte == b'$')
                })
                .count();
            if !self.peek(0).is_some_and(|byte| !byte.is_ascii()) {
                return true;
            }
            match self.peek_char() {
                Some(c) if is_ident_continue(c) => self.pos += c.len_utf8(),
                _ => return true,
            }
        }
    }
}

/// Collects tokens and the trivia flags for the next one; used by every lexer.
pub(crate) struct Builder {
    pub(crate) tokens: Vec<Token>,
    flags: u8,
}

impl Builder {
    pub(crate) fn new() -> Self {
        Self {
            tokens: Vec::new(),
            flags: 0,
        }
    }

    /// Records whitespace or a comment before the next token.
    pub(crate) fn trivia(&mut self, newline: bool) {
        self.flags |= SPACE_BEFORE;
        if newline {
            self.flags |= NEWLINE_BEFORE;
        }
    }

    pub(crate) fn push(&mut self, kind: TokenKind, start: usize, end: usize) {
        self.tokens.push(Token {
            kind,
            start: start as u32,
            end: end as u32,
            flags: self.flags,
        });
        self.flags = 0;
    }

    /// The previous token, if it ends exactly at `pos` (nothing in between).
    pub(crate) fn adjacent(&self, pos: usize) -> Option<&Token> {
        self.tokens
            .last()
            .filter(|token| token.end as usize == pos && self.flags == 0)
    }

    /// Pushes a one-character token (bracket or punctuation) for the character at `cursor`.
    pub(crate) fn push_char(&mut self, cursor: &mut Cursor<'_>) {
        let start = cursor.pos();
        let kind = match cursor.peek(0) {
            Some(b'(' | b'[' | b'{') => TokenKind::Open,
            Some(b')' | b']' | b'}') => TokenKind::Close,
            _ => TokenKind::Punct,
        };
        if kind == TokenKind::Punct && (cursor.eat(b"::") || cursor.eat(b"->")) {
            self.push(kind, start, cursor.pos());
            return;
        }
        cursor.bump_char();
        self.push(kind, start, cursor.pos());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal lexer for bracket tests: every non-space character is one token.
    fn chars(source: &str) -> Tokens<'_> {
        let mut cursor = Cursor::new(source);
        let mut builder = Builder::new();
        while let Some(c) = cursor.peek_char() {
            let start = cursor.pos();
            if c.is_whitespace() {
                builder.trivia(c == '\n');
                cursor.bump_char();
            } else if cursor.ident(false) {
                builder.push(TokenKind::Ident, start, cursor.pos());
            } else {
                builder.push_char(&mut cursor);
            }
        }
        Tokens::new(source, builder.tokens)
    }

    fn partners(source: &str) -> Vec<Option<usize>> {
        let tokens = chars(source);
        (0..tokens.len()).map(|i| tokens.partner(i)).collect()
    }

    #[test]
    fn matches_balanced_nesting() {
        assert_eq!(
            partners("{ ( [ ] ) }"),
            vec![Some(5), Some(4), Some(3), Some(2), Some(1), Some(0)]
        );
    }

    #[test]
    fn a_brace_closes_open_parentheses() {
        assert_eq!(partners("{ ( }"), vec![Some(2), None, Some(0)]);
    }

    #[test]
    fn mismatched_closers_are_stray() {
        assert_eq!(partners("( ] )"), vec![Some(2), None, Some(0)]);
        assert_eq!(partners(") ( )"), vec![None, Some(2), Some(1)]);
        assert_eq!(partners("{ ) }"), vec![Some(2), None, Some(0)]);
    }

    #[test]
    fn closers_recover_to_an_opener_inside_the_same_braces() {
        // The `[` is skipped; the `(` outside the braces is not reachable from inside.
        assert_eq!(partners("( [ )"), vec![Some(2), None, Some(0)]);
        assert_eq!(partners("( { ) }"), vec![None, Some(3), None, Some(1)]);
    }

    #[test]
    fn openers_at_the_end_stay_unmatched() {
        assert_eq!(partners("{ {"), vec![None, None]);
        assert_eq!(partners("}"), vec![None]);
    }

    #[test]
    fn finds_the_token_under_the_cursor() {
        let source = "call(name, x) y";
        let tokens = chars(source);
        let at = |offset: usize| tokens.at(offset).map(|i| tokens.text(i));
        assert_eq!(at(0), Some("call"));
        assert_eq!(at(4), Some("call"), "right after a name, before `(`");
        assert_eq!(at(5), Some("name"));
        assert_eq!(at(9), Some("name"), "right after a name, before `,`");
        assert_eq!(at(10), None, "whitespace after punctuation");
        assert_eq!(at(11), Some("x"));
        assert_eq!(at(12), Some("x"));
        assert_eq!(at(13), None);
        assert_eq!(at(15), Some("y"), "at the end of the text");
        assert_eq!(at(16), None);
        assert_eq!(chars("").at(0), None);
    }

    #[test]
    fn finds_names_in_holes() {
        // A literal `"a{bc}d"` at 2..10 with one hole `bc` at 3..5 of the literal.
        let source = "x \"a{bc}d\"";
        let hole = 3..5;
        let name = |offset| {
            name_in_hole(
                source,
                2..10,
                offset,
                vec![hole.clone()],
                |code: &str, at: usize| Some((code.to_string(), at)),
            )
        };
        assert_eq!(name(5), Some(("bc".to_string(), 0)));
        assert_eq!(name(7), Some(("bc".to_string(), 2)));
        assert_eq!(name(3), None);
        assert_eq!(name(8), None);
    }

    #[test]
    fn finds_whole_words() {
        assert!(contains_word("Interop.Sys.Read(fd)", "Sys"));
        assert!(contains_word("Sys", "Sys"));
        assert!(!contains_word("using System;", "Sys"));
        assert!(!contains_word("MySys _Sys Sys1 $Sys", "Sys"));
        assert!(contains_word("ä Sys ä", "Sys"));
        assert!(!contains_word("äSys", "Sys"));
        assert!(!contains_word("anything", ""));
    }

    #[test]
    fn finds_calls() {
        let tokens = chars("f(x) f (y) g(f) ff(z) f");
        assert_eq!(calls(&tokens, "f"), vec![0..1, 5..6]);
    }

    /// Deterministic pseudo-random bytes (xorshift) to check that lexers are total.
    pub(crate) fn random_text(seed: u64, len: usize) -> String {
        let mut state = seed;
        let alphabet: Vec<char> = "abcXYZ_09 \t\n\r\\\"'`$@#/*(){}[]<>:;.,-+=&|!?%^~ä😀"
            .chars()
            .collect();
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                alphabet[(state % alphabet.len() as u64) as usize]
            })
            .collect()
    }

    #[test]
    fn random_input_does_not_panic() {
        for seed in 1..50 {
            let text = random_text(seed, 2000);
            let tokens = chars(&text);
            for i in 0..tokens.len() {
                if let Some(partner) = tokens.partner(i) {
                    assert_eq!(tokens.partner(partner), Some(i));
                }
            }
        }
    }
}
