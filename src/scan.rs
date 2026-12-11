//! Cursor context (from `turtle-index`'s lexer, over the document text before the cursor)
//! and the name under the cursor.
//! ponytail: re-lexes from the document start on every call (O(doc) per hover/completion;
//! `token_at` calls `ctx` twice). Cache lexer state per line if large files lag.

use std::ops::Range;

use turtle_index::{K, Lexer};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ctx {
    Code,
    Iri,
    Str,
    Comment,
}

/// Appended to the prefix: closes an open `<…` and extends an open string, so the
/// token spanning the prefix end is the one the cursor is inside.
const SENTINEL: char = '>';

/// What kind of text the end of `prefix` (the document text before the cursor) sits in.
pub fn ctx(prefix: &str) -> Ctx {
    let (src, n) = (format!("{prefix}{SENTINEL}"), prefix.len());
    let mut lex = Lexer::new(&src);
    let mut gap = 0;
    while let Some(t) = lex.next_tok() {
        if t.s >= n {
            break;
        }
        if t.e > n {
            return match t.k {
                K::Iri => Ctx::Iri,
                K::Str => Ctx::Str,
                _ => Ctx::Code,
            };
        }
        gap = t.e;
    }
    // Only trivia after the last token: a `#` on the cursor's line is a comment.
    let tail = &prefix[gap..];
    let line = &tail[tail.rfind(['\n', '\r']).map_or(0, |i| i + 1)..];
    if line.contains('#') { Ctx::Comment } else { Ctx::Code }
}

/// Characters of a prefixed name we complete/hover (`.` deliberately excluded, see `word_at`).
pub fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | ':' | '%' | '-')
}

/// Start (byte index in `line`) of the name being typed just before `col`.
pub fn name_start(line: &str, col: usize) -> usize {
    let mut s = col;
    for (i, c) in line[..col].char_indices().rev() {
        if !is_name_char(c) {
            break;
        }
        s = i;
    }
    s
}

#[derive(Debug, PartialEq, Eq)]
pub enum Token<'a> {
    /// `<...>`; `range` includes the brackets, `text` is the inside.
    Iri { range: Range<usize>, text: &'a str },
    /// `pfx:local` (contains a `:`), plain words are not returned.
    PName { range: Range<usize>, text: &'a str },
}

impl Token<'_> {
    pub fn range(&self) -> Range<usize> {
        match self {
            Token::Iri { range, .. } | Token::PName { range, .. } => range.clone(),
        }
    }
}

/// The `<IRI>` or prefixed name under byte column `col` of the line at byte range `line_r`
/// of `text` (the whole document). `None` in comments/strings.
pub fn token_at(text: &str, line_r: Range<usize>, col: usize) -> Option<Token<'_>> {
    let line = &text[line_r.clone()];
    let (before, after) = (&line[..col], &line[col..]);
    let stop = |c: char| c == '<' || c == '>' || c.is_whitespace();
    let open = match before.rfind(stop) {
        Some(l) if before[l..].starts_with('<') => Some(l),
        _ if after.starts_with('<') => Some(col),
        _ => None,
    };
    if let Some(o) = open
        && ctx(&text[..line_r.start + o]) == Ctx::Code
        && let Some(rel) = line[o + 1..].find(stop)
        && line[o + 1 + rel..].starts_with('>')
        && o + 1 + rel >= col
    {
        let end = o + 1 + rel;
        return Some(Token::Iri { range: o..end + 1, text: &line[o + 1..end] });
    }
    let start = name_start(line, col);
    let end = col + line[col..].find(|c: char| !is_name_char(c)).unwrap_or(line.len() - col);
    if ctx(&text[..line_r.start + start]) != Ctx::Code || !line[start..end].contains(':') {
        return None;
    }
    Some(Token::PName { range: start..end, text: &line[start..end] })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctx_line_cases() {
        assert_eq!(ctx("\"e"), Ctx::Str);
        assert_eq!(ctx("\"a\\"), Ctx::Str);
        assert_eq!(ctx("# e"), Ctx::Comment);
        assert_eq!(ctx("<http://x"), Ctx::Iri);
        assert_eq!(ctx("<"), Ctx::Iri);
        assert_eq!(ctx("<a>"), Ctx::Code);
        assert_eq!(ctx("ex:a"), Ctx::Code);
        assert_eq!(ctx("\"a\" b"), Ctx::Code);
        assert_eq!(ctx("'''x'"), Ctx::Str);
    }

    #[test]
    fn ctx_multiline_long_string_and_comment() {
        assert_eq!(ctx("ex:a ex:p \"\"\"x\ny"), Ctx::Str);
        assert_eq!(ctx("ex:a ex:p \"\"\"x\n\"\"\" "), Ctx::Code);
        assert_eq!(ctx("<a> # c\nex:"), Ctx::Code);
        assert_eq!(ctx("ex:a\n# c"), Ctx::Comment);
    }

    #[test]
    fn token_at_skips_name_inside_long_string() {
        let text = "ex:a ex:p \"\"\"x\nex:b";
        let start = text.rfind('\n').unwrap() + 1;
        assert_eq!(token_at(text, start..text.len(), 2), None);
        assert!(token_at("ex:a\nex:b", 5..9, 2).is_some());
    }
}
