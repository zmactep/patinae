//! CIF/STAR format lexer
//!
//! Hand-written byte scanner for tokenizing CIF format files.
//! Operates on `&[u8]` with first-byte dispatch for O(1) token type
//! resolution. All token variants borrow from the input — zero heap
//! allocations.

/// CIF token types — all variants borrow from the input string
#[derive(Debug, Clone, PartialEq)]
pub enum Token<'a> {
    /// data_ block header (the name after `data_`)
    DataBlock(&'a str),
    /// loop_ keyword
    Loop,
    /// _category.item data name (includes leading `_`)
    DataName(&'a str),
    /// Unquoted value
    Value(&'a str),
    /// Single-quoted string (inner content, no quotes)
    SingleQuoted(&'a str),
    /// Double-quoted string (inner content, no quotes)
    DoubleQuoted(&'a str),
    /// Semicolon-delimited text block (content between delimiters)
    TextField(&'a str),
    /// Missing value (.)
    Missing,
    /// Unknown value (?)
    Unknown,
    /// End of input
    Eof,
}

impl<'a> Token<'a> {
    /// Extract string value — zero-copy borrow for all string variants
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Token::Value(s)
            | Token::SingleQuoted(s)
            | Token::DoubleQuoted(s)
            | Token::TextField(s)
            | Token::DataBlock(s)
            | Token::DataName(s) => Some(s),
            _ => None,
        }
    }

    /// Check if this token represents a missing or unknown value
    #[allow(dead_code)]
    pub fn is_missing(&self) -> bool {
        matches!(self, Token::Missing | Token::Unknown)
    }
}

#[inline(always)]
fn is_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

/// Scans borrowed tokens and keeps only the next token in memory.
pub(super) struct Lexer<'a> {
    input: &'a str,
    pos: usize,
    at_line_start: bool,
    lookahead: Token<'a>,
}

impl<'a> Lexer<'a> {
    pub(super) fn new(input: &'a str) -> Self {
        let mut lexer = Self {
            input,
            pos: 0,
            at_line_start: true,
            lookahead: Token::Eof,
        };
        lexer.advance();
        lexer
    }

    pub(super) fn peek(&self) -> &Token<'a> {
        &self.lookahead
    }

    pub(super) fn next(&mut self) -> Token<'a> {
        let token = std::mem::replace(&mut self.lookahead, Token::Eof);
        self.advance();
        token
    }

    /// Consume one value, leaving structural tokens in place.
    /// The inner option distinguishes a missing or unknown value from text.
    pub(super) fn next_value(&mut self) -> Option<Option<&'a str>> {
        let value = self.peek_value()?;
        self.advance();
        Some(value)
    }

    fn peek_value(&self) -> Option<Option<&'a str>> {
        match self.lookahead {
            Token::Value(s)
            | Token::SingleQuoted(s)
            | Token::DoubleQuoted(s)
            | Token::TextField(s) => Some(Some(s)),
            Token::Missing | Token::Unknown => Some(None),
            Token::DataBlock(_) | Token::DataName(_) | Token::Loop | Token::Eof => None,
        }
    }

    /// Fill a logical loop row, leaving the next token in lookahead.
    pub(super) fn read_row(&mut self, row: &mut [Option<&'a str>]) -> usize {
        let mut count = 0;
        while count < row.len() {
            let Some(value) = self.peek_value() else {
                break;
            };
            row[count] = value;
            count += 1;

            // The cursor is already past lookahead. Scan a run of plain values
            // before refreshing it at the next special token or row boundary.
            while count < row.len() {
                let Some(value) = self.plain_value() else {
                    break;
                };
                row[count] = Some(value);
                count += 1;
            }
            self.advance();
        }
        count
    }

    #[inline]
    fn plain_value(&mut self) -> Option<&'a str> {
        let bytes = self.input.as_bytes();
        let mut start = self.pos;
        while bytes.get(start) == Some(&b' ') {
            start += 1;
        }
        // Only accept unambiguous starts of atom-site numbers and identifiers.
        if !matches!(bytes.get(start)?, b'0'..=b'9' | b'A'..=b'Z' | b'+' | b'-') {
            return None;
        }

        // All whitespace and the comment marker are at or below '#'. Only
        // commit a space-terminated value, leaving every other case to advance().
        let mut end = start + 1;
        while *bytes.get(end)? > b'#' {
            end += 1;
        }
        if bytes[end] != b' ' {
            return None;
        }
        self.pos = end + 1;
        Some(&self.input[start..end])
    }

    fn advance(&mut self) {
        let input = self.input;
        let bytes = input.as_bytes();
        let len = bytes.len();
        let mut pos = self.pos;
        let mut at_line_start = self.at_line_start;

        while pos < len {
            match bytes[pos] {
                b' ' | b'\t' | b'\r' => {
                    pos += 1;
                    at_line_start = false;
                }
                b'\n' => {
                    pos += 1;
                    at_line_start = true;
                }
                b'#' => {
                    pos += 1;
                    while pos < len && bytes[pos] != b'\n' {
                        pos += 1;
                    }
                }
                _ => break,
            }
        }

        if pos == len {
            self.pos = pos;
            self.lookahead = Token::Eof;
            return;
        }

        let start = pos;
        self.lookahead = match bytes[pos] {
            quote @ (b'\'' | b'"') => {
                pos += 1;
                while pos < len && bytes[pos] != quote {
                    pos += 1;
                }
                let content = &input[start + 1..pos];
                if pos < len {
                    pos += 1;
                }
                if quote == b'\'' {
                    Token::SingleQuoted(content)
                } else {
                    Token::DoubleQuoted(content)
                }
            }
            b';' if at_line_start => {
                pos += 1;
                while pos < len && !(bytes[pos] == b'\n' && bytes.get(pos + 1) == Some(&b';')) {
                    pos += 1;
                }
                let content = &input[start + 1..pos];
                if pos < len {
                    pos += 2;
                }
                Token::TextField(content)
            }
            b'_' => {
                while pos < len && !is_whitespace(bytes[pos]) {
                    pos += 1;
                }
                Token::DataName(&input[start..pos])
            }
            b'd' if bytes[pos..].starts_with(b"data_") => {
                pos += 5;
                while pos < len && !is_whitespace(bytes[pos]) {
                    pos += 1;
                }
                Token::DataBlock(&input[start + 5..pos])
            }
            b'l' if bytes[pos..].starts_with(b"loop_")
                && (pos + 5 == len || is_whitespace(bytes[pos + 5])) =>
            {
                pos += 5;
                Token::Loop
            }
            _ => {
                // The first byte has already passed the whitespace and comment checks.
                pos += 1;
                while pos < len && !is_whitespace(bytes[pos]) && bytes[pos] != b'#' {
                    pos += 1;
                }
                match &input[start..pos] {
                    "." => Token::Missing,
                    "?" => Token::Unknown,
                    value => Token::Value(value),
                }
            }
        };
        self.pos = pos;
        self.at_line_start = false;
    }
}

/// Collect all borrowed CIF tokens, including the final EOF marker.
pub fn tokenize(input: &str) -> Vec<Token<'_>> {
    let mut lexer = Lexer::new(input);
    let mut tokens = Vec::with_capacity(input.len() / 5);
    while !matches!(lexer.peek(), Token::Eof) {
        tokens.push(lexer.next());
    }
    tokens.push(Token::Eof);
    tokens
}

#[test]
fn loop_rows_match_individual_values_and_preserve_lookahead() {
    for input in [
        "1 A B C 2 D e f 3 g",
        "1 +2 -3.4 C1' C! C\"A Eα F;2 0",
        "1 'a b' \"c d\" e 'f'\"g\"h",
        "1 A#skip\r\nb\t'c#d' # trailing\n2 e f g#end",
        "1\t2\r\n3 4\r\n;line one\r\n# line two\r\n;\t5 6 7",
        "1  ;inline \r;also_inline\n ;indented\n;unterminated",
        "1 . ? .5 ?x '.' \"?\" 8",
        "1 _entry.id after",
        "1 A data_next _entry.id after",
        "1 A B loop_ _next.id 2",
        "1 loop_extra loop_#comment\n2 Data_X LOOP_ _x#y",
        "1 '_name' \"data_block\" 'loop_' μβ 3 'open",
        "1 A B C _next.id 2",
        "1 A B C",
        "1 A B   # end",
        "loop_",
        "",
    ] {
        for width in 1..=5 {
            let mut rows = Lexer::new(input);
            let mut values = Lexer::new(input);
            let mut row = vec![None; width];
            loop {
                let expected: Vec<_> = (0..width).map_while(|_| values.next_value()).collect();
                let count = rows.read_row(&mut row);
                assert_eq!(&row[..count], expected, "{input:?}, width {width}");
                assert_eq!(rows.peek(), values.peek(), "{input:?}, width {width}");
                if count < width {
                    break;
                }
            }
        }
    }
}

#[test]
fn quotes_and_comments_preserve_token_boundaries() {
    assert_eq!(
        tokenize("a#ignored\r\n'# .'\"?\" . ? .5 ?x # tail\r\n'open"),
        [
            Token::Value("a"),
            Token::SingleQuoted("# ."),
            Token::DoubleQuoted("?"),
            Token::Missing,
            Token::Unknown,
            Token::Value(".5"),
            Token::Value("?x"),
            Token::SingleQuoted("open"),
            Token::Eof,
        ]
    );
    assert_eq!(
        tokenize("data_A#B _x#y loop_#comment\nloop_ \"open"),
        [
            Token::DataBlock("A#B"),
            Token::DataName("_x#y"),
            Token::Value("loop_"),
            Token::Loop,
            Token::DoubleQuoted("open"),
            Token::Eof,
        ]
    );
}

#[test]
fn text_fields_require_column_one_and_keep_carriage_returns() {
    assert_eq!(
        tokenize(" ;a\r\n;one\r\n# two\r\n;after\r;three\n;open\nend"),
        [
            Token::Value(";a"),
            Token::TextField("one\r\n# two\r"),
            Token::Value("after"),
            Token::Value(";three"),
            Token::TextField("open\nend"),
            Token::Eof,
        ]
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_quoted() {
        let tokens = tokenize("'hello world' \"foo bar\"");
        assert_eq!(tokens[0], Token::SingleQuoted("hello world"));
        assert_eq!(tokens[1], Token::DoubleQuoted("foo bar"));
    }

    #[test]
    fn test_special_values() {
        let tokens = tokenize(". ? 42");
        assert_eq!(tokens[0], Token::Missing);
        assert_eq!(tokens[1], Token::Unknown);
        assert_eq!(tokens[2], Token::Value("42"));
    }

    #[test]
    fn test_text_field() {
        let tokens = tokenize(";\nsome text\n;");
        assert_eq!(tokens[0], Token::TextField("\nsome text"));
        assert_eq!(tokens[1], Token::Eof);
    }

    #[test]
    fn test_comments() {
        let tokens = tokenize("value1 # comment\nvalue2");
        assert_eq!(tokens[0], Token::Value("value1"));
        assert_eq!(tokens[1], Token::Value("value2"));
    }

    #[test]
    fn test_tokenize_full() {
        let cif = "data_TEST\n_cell.length_a 10.0\nloop_\n_atom_site.id\n1\n2\n";
        let tokens = tokenize(cif);

        assert_eq!(tokens[0], Token::DataBlock("TEST"));
        assert_eq!(tokens[1], Token::DataName("_cell.length_a"));
        assert_eq!(tokens[2], Token::Value("10.0"));
        assert_eq!(tokens[3], Token::Loop);
        assert_eq!(tokens[4], Token::DataName("_atom_site.id"));
        assert_eq!(tokens[5], Token::Value("1"));
        assert_eq!(tokens[6], Token::Value("2"));
        assert_eq!(tokens[7], Token::Eof);
    }

    #[test]
    fn test_loop_not_prefix() {
        // "loop_extra" should be an unquoted value, not Loop + "extra"
        let tokens = tokenize("loop_extra");
        assert_eq!(tokens[0], Token::Value("loop_extra"));
        assert_eq!(tokens[1], Token::Eof);
    }

    #[test]
    fn test_semicolon_not_at_line_start() {
        // ; in the middle of a line is an unquoted value, not a text field
        let tokens = tokenize("value ;stuff");
        assert_eq!(tokens[0], Token::Value("value"));
        assert_eq!(tokens[1], Token::Value(";stuff"));
    }
}
