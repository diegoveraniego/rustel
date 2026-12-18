//! Lexical scanner for bounded SuperCollider (`sclang`) source text.

/// Maximum accepted SuperCollider source size in bytes.
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub message: String,
    pub offset: Option<usize>,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Diagnostic {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    Number(f64),
    String(String),
    Symbol(String),
    Ident(String),
    EnvVar(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Pipe,
    Comma,
    Semicolon,
    Colon,
    Dot,
    Assign,
    Plus,
    PlusPlus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    Backtick,
    Hash,
    Question,
    QuestionQuestion,
    At,
    Pow,
    DotDot,
    Ellipsis,
    Compose,
    Arrow,
    LeftArrow,
    ColonColon,
    AndAnd,
    OrOr,
    Amp,
    Shl,
    Shr,
    ProxyChain,
    Eq,
    Neq,
    Lt,
    Le,
    Gt,
    Ge,
    Eof,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

pub fn tokenize(source: &str) -> Result<Vec<Token>, Diagnostic> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(Diagnostic {
            message: format!("supercollider: source exceeds {MAX_SOURCE_BYTES} bytes"),
            offset: Some(source.floor_char_boundary(MAX_SOURCE_BYTES)),
        });
    }

    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // Line comment: // ...
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // Nested block comment: /* ... */
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            let mut depth = 1usize;
            while i + 1 < len && depth > 0 {
                if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                return Err(Diagnostic {
                    message: "supercollider: unterminated block comment".to_owned(),
                    offset: Some(start),
                });
            }
            continue;
        }

        let start = i;

        // Symbol literal: \name
        if b == b'\\' {
            i += 1;
            let name_start = i;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            if i == name_start {
                tokens.push(Token {
                    kind: TokenKind::Symbol(String::new()),
                    span: Span { start, end: i },
                });
                continue;
            }
            tokens.push(Token {
                kind: TokenKind::Symbol(source[name_start..i].to_owned()),
                span: Span { start, end: i },
            });
            continue;
        }

        // Quoted symbol literal: 'name'
        if b == b'\'' {
            let (text, next) = scan_quoted(source, i, b'\'')?;
            i = next;
            tokens.push(Token {
                kind: TokenKind::Symbol(text),
                span: Span { start, end: i },
            });
            continue;
        }

        // String literal: "..."
        if b == b'"' {
            let (text, next) = scan_quoted(source, i, b'"')?;
            i = next;
            tokens.push(Token {
                kind: TokenKind::String(text),
                span: Span { start, end: i },
            });
            continue;
        }

        // Environment variable: ~name
        if b == b'~' {
            i += 1;
            let name_start = i;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            if i == name_start {
                return Err(Diagnostic {
                    message: "supercollider: expected environment variable name after '~'"
                        .to_owned(),
                    offset: Some(start),
                });
            }
            tokens.push(Token {
                kind: TokenKind::EnvVar(source[name_start..i].to_owned()),
                span: Span { start, end: i },
            });
            continue;
        }

        // SuperCollider character literal (`$a`, `$\n`, `$ `) -> single-char string
        if b == b'$' && i + 1 < len {
            i += 1;
            let ch = if bytes[i] == b'\\' {
                if i + 1 >= len {
                    return Err(Diagnostic {
                        message: "supercollider: unterminated character escape".to_owned(),
                        offset: Some(start),
                    });
                }
                i += 1;
                let c = source[i..].chars().next().unwrap_or(' ');
                i += c.len_utf8();
                match c {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    other => other,
                }
            } else {
                let c = source[i..].chars().next().unwrap_or(' ');
                i += c.len_utf8();
                c
            };
            tokens.push(Token {
                kind: TokenKind::String(ch.to_string()),
                span: Span { start, end: i },
            });
            continue;
        }

        // Number literal (keep `.digit` immediately after a binary operator as an adverb, e.g. `+.1`).
        let adjacent_binop = tokens.last().is_some_and(|prev| {
            prev.span.end == start
                && matches!(
                    prev.kind,
                    TokenKind::Plus
                        | TokenKind::PlusPlus
                        | TokenKind::Minus
                        | TokenKind::Star
                        | TokenKind::Slash
                        | TokenKind::Percent
                        | TokenKind::Pow
                        | TokenKind::Eq
                        | TokenKind::Neq
                        | TokenKind::Lt
                        | TokenKind::Le
                        | TokenKind::Gt
                        | TokenKind::Ge
                        | TokenKind::Amp
                        | TokenKind::Shl
                        | TokenKind::Shr
                )
        });
        if b.is_ascii_digit()
            || (b == b'.' && !adjacent_binop && i + 1 < len && bytes[i + 1].is_ascii_digit())
        {
            let mut has_dot = b == b'.';
            let mut has_exp = false;
            i += 1;
            while i < len {
                let c = bytes[i];
                if c.is_ascii_digit() {
                    i += 1;
                } else if c == b'.' && !has_dot && i + 1 < len && bytes[i + 1].is_ascii_digit() {
                    has_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
                let exp_pos = i;
                i += 1;
                if i < len && (bytes[i] == b'+' || bytes[i] == b'-') {
                    i += 1;
                }
                let digits_start = i;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i == digits_start {
                    i = exp_pos;
                } else {
                    has_exp = true;
                }
            }
            let slice = &source[start..i];
            let mut value = slice.parse::<f64>().map_err(|_| Diagnostic {
                message: format!("supercollider: invalid number literal `{slice}`"),
                offset: Some(start),
            })?;
            // SuperCollider `0.5pi`, `2pi` numeric suffix, or `2b`/`2bb`/`4s`/`4ss` degree accidentals.
            if i + 2 <= len
                && bytes[i] == b'p'
                && bytes[i + 1] == b'i'
                && (i + 2 == len || !is_ident_continue(bytes[i + 2]))
            {
                value *= std::f64::consts::PI;
                i += 2;
            } else if !has_dot && !has_exp && i < len && (bytes[i] == b'b' || bytes[i] == b's') {
                let acc = bytes[i];
                let mut acc_count = 0usize;
                while i + acc_count < len && bytes[i + acc_count] == acc && acc_count < 4 {
                    acc_count += 1;
                }
                if i + acc_count == len || !is_ident_continue(bytes[i + acc_count]) {
                    let delta = 0.1 * acc_count as f64;
                    value = if acc == b'b' {
                        value - delta
                    } else {
                        value + delta
                    };
                    i += acc_count;
                }
            }
            tokens.push(Token {
                kind: TokenKind::Number(value),
                span: Span { start, end: i },
            });
            continue;
        }

        // Identifier or class name
        if is_ident_start(b) {
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            tokens.push(Token {
                kind: TokenKind::Ident(source[start..i].to_owned()),
                span: Span { start, end: i },
            });
            continue;
        }

        // Three-character operators
        if i + 2 < len && b == b'<' && bytes[i + 1] == b'>' && bytes[i + 2] == b'>' {
            i += 3;
            tokens.push(Token {
                kind: TokenKind::ProxyChain,
                span: Span { start, end: i },
            });
            continue;
        }
        if i + 2 < len && b == b'.' && bytes[i + 1] == b'.' && bytes[i + 2] == b'.' {
            i += 3;
            tokens.push(Token {
                kind: TokenKind::Ellipsis,
                span: Span { start, end: i },
            });
            continue;
        }

        // Two-character operators
        if i + 1 < len {
            let pair = (b, bytes[i + 1]);
            let two = match pair {
                (b'*', b'*') => Some(TokenKind::Pow),
                (b'+', b'+') => Some(TokenKind::PlusPlus),
                (b'.', b'.') => Some(TokenKind::DotDot),
                (b'<', b'>') => Some(TokenKind::Compose),
                (b'-', b'>') => Some(TokenKind::Arrow),
                (b'<', b'-') => Some(TokenKind::LeftArrow),
                (b':', b':') => Some(TokenKind::ColonColon),
                (b'=', b'=') => Some(TokenKind::Eq),
                (b'!', b'=') => Some(TokenKind::Neq),
                (b'<', b'=') => Some(TokenKind::Le),
                (b'>', b'=') => Some(TokenKind::Ge),
                (b'&', b'&') => Some(TokenKind::AndAnd),
                (b'|', b'|') => Some(TokenKind::OrOr),
                (b'<', b'<') => Some(TokenKind::Shl),
                (b'>', b'>') => Some(TokenKind::Shr),
                (b'?', b'?') => Some(TokenKind::QuestionQuestion),
                _ => None,
            };
            if let Some(kind) = two {
                i += 2;
                tokens.push(Token {
                    kind,
                    span: Span { start, end: i },
                });
                continue;
            }
        }

        let single = match b {
            b'(' => TokenKind::LParen,
            b')' => TokenKind::RParen,
            b'[' => TokenKind::LBracket,
            b']' => TokenKind::RBracket,
            b'{' => TokenKind::LBrace,
            b'}' => TokenKind::RBrace,
            b'|' => TokenKind::Pipe,
            b',' => TokenKind::Comma,
            b';' => TokenKind::Semicolon,
            b':' => TokenKind::Colon,
            b'.' => TokenKind::Dot,
            b'=' => TokenKind::Assign,
            b'+' => TokenKind::Plus,
            b'-' => TokenKind::Minus,
            b'*' => TokenKind::Star,
            b'/' => TokenKind::Slash,
            b'%' => TokenKind::Percent,
            b'!' => TokenKind::Bang,
            b'`' => TokenKind::Backtick,
            b'#' => TokenKind::Hash,
            b'?' => TokenKind::Question,
            b'@' => TokenKind::At,
            b'<' => TokenKind::Lt,
            b'>' => TokenKind::Gt,
            b'&' => TokenKind::Amp,
            _ => {
                let ch = source[i..].chars().next().unwrap_or('?');
                return Err(Diagnostic {
                    message: format!("supercollider: unexpected character `{ch}`"),
                    offset: Some(start),
                });
            }
        };
        i += 1;
        tokens.push(Token {
            kind: single,
            span: Span { start, end: i },
        });
    }

    tokens.push(Token {
        kind: TokenKind::Eof,
        span: Span {
            start: len,
            end: len,
        },
    });
    Ok(tokens)
}

fn scan_quoted(source: &str, start: usize, quote: u8) -> Result<(String, usize), Diagnostic> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = start + 1;
    let mut out = String::new();
    while i < len {
        let b = bytes[i];
        if b == quote {
            return Ok((out, i + 1));
        }
        if b == b'\\' && i + 1 < len {
            let Some(escaped) = source[i + 1..].chars().next() else {
                break;
            };
            match escaped {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                '\'' => out.push('\''),
                other => out.push(other),
            }
            i += 1 + escaped.len_utf8();
            continue;
        }
        let Some(ch) = source[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    let label = if quote == b'"' { "string" } else { "symbol" };
    Err(Diagnostic {
        message: format!("supercollider: unterminated {label} literal"),
        offset: Some(start),
    })
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_synthdef_and_comments() {
        let src = r#"
            // bass synth
            /* nested /* comment */ ok */
            SynthDef(\acid, { |freq = 220, amp = 0.2|
                var sig = RLPF.ar(Saw.ar(freq), 1200, 0.3);
                Out.ar(0, Pan2.ar(sig * amp, 0));
            }).add;
        "#;
        let tokens = tokenize(src).expect("tokenize");
        assert!(
            tokens
                .iter()
                .any(|t| t.kind == TokenKind::Ident("SynthDef".into()))
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.kind == TokenKind::Symbol("acid".into()))
        );
        assert!(tokens.iter().any(|t| t.kind == TokenKind::Pipe));
    }

    #[test]
    fn reports_unterminated_string() {
        let err = tokenize("\"hello").expect_err("unterminated");
        assert_eq!(err.offset, Some(0));
    }

    #[test]
    fn escaped_non_ascii_chars_in_quotes_do_not_panic() {
        let str_toks = tokenize("\"\\é\"").expect("escaped utf8 string");
        assert!(matches!(str_toks[0].kind, TokenKind::String(ref s) if s == "é"));
        let sym_toks = tokenize("'\\é'").expect("escaped utf8 symbol");
        assert!(matches!(sym_toks[0].kind, TokenKind::Symbol(ref s) if s == "é"));
    }
}
