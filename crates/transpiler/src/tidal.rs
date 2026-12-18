/*
tidal.rs - Bounded Haskell/Tidal expression parser
Operator semantics follow Strudel packages/tidal/tidal.mjs and packages/hs2js.
Copyright (C) 2022 Strudel contributors

Rust implementation and additions:
Copyright (C) 2026 Rustel contributors

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU Affero General Public License as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version.
*/

//! Bounded Haskell/Tidal parser for `tidal\`...\``.

pub const MAX_TIDAL_SOURCE_BYTES: usize = 64 * 1024;
const MAX_TIDAL_TOKENS: usize = 8_192;
const MAX_TIDAL_DEPTH: usize = 64;
const MAX_TIDAL_NODES: usize = 4_096;

#[derive(Clone, Debug, PartialEq)]
enum TokenKind {
    Ident(String),
    Number(String),
    String(String),
    Op(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Semi,
    Backslash,
    Equals,
    Arrow,
    DotDot,
    BacktickIdent(String),
    KwLet,
    KwIn,
    KwDo,
    KwWhere,
    KwIf,
    KwThen,
    KwElse,
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    /// UTF-8 byte offset of the token start within the Tidal snippet.
    byte_start: usize,
    /// Zero-based column on its line, for layout statement breaks.
    col: usize,
    /// Line number (zero-based).
    line: usize,
}

struct Lexer<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
    line: usize,
    col: usize,
    /// Where the token being read began: the place a lexing error marks.
    token_start: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            src,
            pos: 0,
            line: 0,
            col: 0,
            token_start: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 0;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), String> {
        loop {
            while let Some(ch) = self.peek() {
                if ch.is_whitespace() {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.rest().starts_with("--") {
                // Haskell line comments only start on `--` not followed by another operator char
                // (except `-`), matching standard Haskell `--` / `---` comments.
                let after = self.rest()[2..].chars().next();
                if after.is_none_or(|c| c == '-' || !is_op_char(c)) {
                    while let Some(ch) = self.bump() {
                        if ch == '\n' {
                            break;
                        }
                    }
                    continue;
                }
            }
            if self.rest().starts_with("{-") {
                self.bump();
                self.bump();
                let mut depth = 1usize;
                while depth > 0 {
                    if self.rest().starts_with("{-") {
                        self.bump();
                        self.bump();
                        depth += 1;
                    } else if self.rest().starts_with("-}") {
                        self.bump();
                        self.bump();
                        depth -= 1;
                    } else if self.bump().is_none() {
                        return Err("tidal: unterminated block comment".into());
                    }
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    fn tokenize(&mut self) -> Result<Vec<Token>, String> {
        let mut tokens = Vec::new();
        loop {
            self.token_start = self.pos;
            self.skip_ws_and_comments()?;
            self.token_start = self.pos;
            let Some(ch) = self.peek() else {
                break;
            };
            if tokens.len() >= MAX_TIDAL_TOKENS {
                return Err("tidal: source exceeds token limit".into());
            }
            let byte_start = self.pos;
            let col = self.col;
            let line = self.line;

            let kind = match ch {
                '(' => {
                    self.bump();
                    TokenKind::LParen
                }
                ')' => {
                    self.bump();
                    TokenKind::RParen
                }
                '[' => {
                    self.bump();
                    TokenKind::LBracket
                }
                ']' => {
                    self.bump();
                    TokenKind::RBracket
                }
                '{' => {
                    self.bump();
                    TokenKind::LBrace
                }
                '}' => {
                    self.bump();
                    TokenKind::RBrace
                }
                ',' => {
                    self.bump();
                    TokenKind::Comma
                }
                ';' => {
                    self.bump();
                    TokenKind::Semi
                }
                '\\' => {
                    self.bump();
                    TokenKind::Backslash
                }
                '`' => TokenKind::BacktickIdent(self.read_backtick_ident()?),
                '"' => TokenKind::String(self.read_string('"')?),
                '\'' => TokenKind::String(self.read_string('\'')?),
                c if c.is_ascii_digit()
                    || (c == '.'
                        && self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit)) =>
                {
                    TokenKind::Number(self.read_number())
                }
                c if c.is_ascii_alphabetic() || c == '_' => {
                    let ident = self.read_ident();
                    match ident.as_str() {
                        "let" => TokenKind::KwLet,
                        "in" => TokenKind::KwIn,
                        "do" => TokenKind::KwDo,
                        "where" => TokenKind::KwWhere,
                        "if" => TokenKind::KwIf,
                        "then" => TokenKind::KwThen,
                        "else" => TokenKind::KwElse,
                        _ => TokenKind::Ident(ident),
                    }
                }
                c if is_op_char(c) => self.read_operator(),
                other => {
                    return Err(format!("tidal: unexpected character '{other}'"));
                }
            };
            tokens.push(Token {
                kind,
                byte_start,
                col,
                line,
            });
        }
        Ok(tokens)
    }

    fn read_string(&mut self, quote: char) -> Result<String, String> {
        self.bump();
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            if ch == quote {
                return Ok(out);
            }
            if ch == '\\' {
                let Some(esc) = self.bump() else {
                    return Err("tidal: unterminated string escape".into());
                };
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            } else {
                out.push(ch);
            }
        }
        Err("tidal: unterminated string literal".into())
    }

    fn read_number(&mut self) -> String {
        let start = self.pos;
        let mut saw_dot = false;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                self.bump();
            } else if ch == '.' && !saw_dot {
                let next_is_digit = self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit);
                if next_is_digit {
                    saw_dot = true;
                    self.bump();
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            let saved = (self.pos, self.line, self.col);
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            let digits_start = self.pos;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
            }
            if self.pos == digits_start {
                (self.pos, self.line, self.col) = saved;
            }
        }
        self.src[start..self.pos].to_owned()
    }

    fn read_ident(&mut self) -> String {
        let start = self.pos;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '\'' {
                self.bump();
            } else {
                break;
            }
        }
        self.src[start..self.pos].to_owned()
    }

    fn read_backtick_ident(&mut self) -> Result<String, String> {
        self.bump(); // opening '`'
        let Some(first) = self.peek() else {
            return Err("tidal: unterminated backtick infix operator".into());
        };
        if !(first.is_ascii_alphabetic() || first == '_') {
            return Err(format!(
                "tidal: expected identifier inside backticks, found '{first}'"
            ));
        }
        let ident = self.read_ident();
        if self.peek() != Some('`') {
            return Err("tidal: expected closing '`' after infix identifier".into());
        }
        self.bump(); // closing '`'
        Ok(ident)
    }

    fn read_operator(&mut self) -> TokenKind {
        // Longest first, so `||+` is not read as `||` and `+`.
        const MULTI: &[&str] = &[
            "||**", "|**|", "|**", "**|", "||+", "||-", "||*", "||/", "||%", "||<", "||>", "|%|",
            "|<|", "|%", "%|", "|<", "<|", "**", "::", "=>", "|+|", "|-|", "|*|", "|/|", "|>|",
            "|#|", "|+", "+|", "|-", "-|", "|*", "*|", "|/", "/|", "|>", ">|", "|#", "#|", "~>",
            "<~", "<$>", "->", "..", "++", "==", "/=", "<=", ">=", "&&", "||",
        ];
        for op in MULTI {
            if self.rest().starts_with(op) {
                for _ in 0..op.len() {
                    self.bump();
                }
                return match *op {
                    "->" => TokenKind::Arrow,
                    ".." => TokenKind::DotDot,
                    other => TokenKind::Op(other.to_owned()),
                };
            }
        }
        let ch = self.bump().expect("operator char");
        if ch == '=' {
            TokenKind::Equals
        } else {
            TokenKind::Op(ch.to_string())
        }
    }
}

fn is_op_char(ch: char) -> bool {
    matches!(
        ch,
        '$' | '&' | '#' | '>' | '<' | '+' | '-' | '*' | '/' | '%' | '.' | '=' | '|' | '~' | ':'
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Assoc {
    Left,
    Right,
}

fn operator_info(op: &str) -> Option<(u8, Assoc)> {
    Some(match op {
        "$" => (0, Assoc::Right),
        "&" => (1, Assoc::Left),
        "||" => (2, Assoc::Left),
        "&&" => (3, Assoc::Left),
        "#" | ">" | "|#" | "#|" | "|#|" | "|>" | ">|" | "|>|" | "||>" | "|<" | "<|" | "|<|"
        | "||<" | "<$>" | "==" | "/=" | "<" | "<=" | ">=" => (4, Assoc::Left),
        ":" | "++" => (5, Assoc::Right),
        "+" | "-" | "|+" | "+|" | "|+|" | "||+" | "|-" | "-|" | "|-|" | "||-" => (6, Assoc::Left),
        "*" | "/" | "%" | "**" | "|*" | "*|" | "|*|" | "||*" | "|/" | "/|" | "|/|" | "||/"
        | "|%" | "%|" | "|%|" | "||%" | "|**" | "**|" | "|**|" | "||**" => (7, Assoc::Left),
        "~>" | "<~" => (8, Assoc::Left),
        "." => (9, Assoc::Right),
        _ => return None,
    })
}

/// The library name a Tidal name stands for. Tidal spells a few of the
/// library's functions its own way: `up` has been `note` since Tidal 1.0.
/// Outside Tidal, `up` is an extension that writes controls. `fmap` is the
/// library's `withValue`, which has that name only as a method.
pub fn tidal_library_name(name: &str) -> &str {
    match name {
        "up" => "note",
        "fmap" => "withValue",
        other => other,
    }
}

/// A parsed Tidal program consisting of top-level bindings and expressions.
#[derive(Clone, Debug)]
pub struct TidalProgram {
    pub stmts: Vec<TidalStmt>,
}

/// One top-level statement in a Tidal program.
#[derive(Clone, Debug)]
pub enum TidalStmt {
    Bind {
        name: String,
        params: Vec<String>,
        body: TidalExpr,
    },
    Expr(TidalExpr),
}

/// One parsed Tidal expression node.
#[derive(Clone, Debug)]
pub enum TidalExpr {
    Number(f64),
    Neg(Box<TidalExpr>),
    MiniString {
        value: String,
        byte_start: usize,
    },
    Var(String),
    Apply(Box<TidalExpr>, Box<TidalExpr>),
    Infix {
        op: String,
        left: Box<TidalExpr>,
        right: Box<TidalExpr>,
    },
    OpFn(String),
    LeftSection {
        left: Box<TidalExpr>,
        op: String,
    },
    RightSection {
        op: String,
        right: Box<TidalExpr>,
    },
    Lambda {
        params: Vec<String>,
        body: Box<TidalExpr>,
    },
    List(Vec<TidalExpr>),
    Tuple(Vec<TidalExpr>),
    Range(Box<TidalExpr>, Box<TidalExpr>),
    Let {
        bindings: Vec<(String, Vec<String>, TidalExpr)>,
        body: Box<TidalExpr>,
    },
    If {
        cond: Box<TidalExpr>,
        then_branch: Box<TidalExpr>,
        else_branch: Box<TidalExpr>,
    },
    Do(Vec<TidalStmt>),
    Unit,
}

type Stmt = TidalStmt;
type Expr = TidalExpr;

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    base_col: usize,
    depth: usize,
    nodes: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        let base_col = tokens.first().map_or(0, |t| t.col);
        Self {
            tokens,
            pos: 0,
            base_col,
            depth: 0,
            nodes: 0,
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    /// Where parsing stopped: the token it could not take, or the last one
    /// when the snippet ended too soon.
    fn stopped_at(&self) -> Option<usize> {
        self.tokens
            .get(self.pos)
            .or_else(|| self.tokens.last())
            .map(|token| token.byte_start)
    }

    fn bump(&mut self) -> Option<&Token> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn count_node(&mut self) -> Result<(), String> {
        self.nodes += 1;
        if self.nodes > MAX_TIDAL_NODES {
            return Err("tidal: expression exceeds AST node limit".into());
        }
        Ok(())
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_TIDAL_DEPTH {
            return Err("tidal: expression nesting exceeds limit".into());
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn is_stmt_boundary(&self, min_col: usize) -> bool {
        let Some(next) = self.peek() else {
            return true;
        };
        if matches!(
            next.kind,
            TokenKind::Semi
                | TokenKind::RBrace
                | TokenKind::KwIn
                | TokenKind::KwWhere
                | TokenKind::KwThen
                | TokenKind::KwElse
        ) {
            return true;
        }
        if self.pos == 0 {
            return false;
        }
        let prev = &self.tokens[self.pos - 1];
        if next.line <= prev.line || next.col > min_col {
            return false;
        }
        // Continuation if previous token expects a RHS or next token is a binary operator.
        if matches!(
            prev.kind,
            TokenKind::Op(_)
                | TokenKind::BacktickIdent(_)
                | TokenKind::Equals
                | TokenKind::Arrow
                | TokenKind::Comma
                | TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::LBrace
                | TokenKind::KwLet
                | TokenKind::KwIn
                | TokenKind::KwDo
                | TokenKind::KwWhere
                | TokenKind::KwIf
                | TokenKind::KwThen
                | TokenKind::KwElse
                | TokenKind::Backslash
        ) {
            return false;
        }
        if matches!(
            next.kind,
            TokenKind::Op(_)
                | TokenKind::BacktickIdent(_)
                | TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::Comma
        ) {
            return false;
        }
        true
    }

    fn parse_program(&mut self) -> Result<Vec<Stmt>, String> {
        let mut stmts = Vec::new();
        while let Some(tok) = self.peek() {
            if tok.kind == TokenKind::Semi {
                self.bump();
                continue;
            }
            self.parse_stmt_into(self.base_col, &mut stmts)?;
            while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Semi)) {
                self.bump();
            }
        }
        Ok(stmts)
    }

    fn try_binding_head(&self) -> Option<(String, Vec<String>, usize)> {
        let mut idx = self.pos;
        let TokenKind::Ident(name) = &self.tokens.get(idx)?.kind else {
            return None;
        };
        let head_line = self.tokens[idx].line;
        idx += 1;
        let mut params = Vec::new();
        while let Some(tok) = self.tokens.get(idx) {
            if tok.line != head_line {
                return None;
            }
            match &tok.kind {
                TokenKind::Equals => return Some((name.clone(), params, idx + 1)),
                TokenKind::Ident(p) => {
                    params.push(p.clone());
                    idx += 1;
                }
                _ => return None,
            }
        }
        None
    }

    fn parse_where_clause(&mut self, base_expr: Expr) -> Result<Expr, String> {
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::KwWhere)) {
            return Ok(base_expr);
        }
        self.enter()?;
        self.bump(); // 'where'
        let result = (|| {
            self.count_node()?;
            let bindings = self.parse_binding_block()?;
            if bindings.is_empty() {
                return Err("tidal: expected at least one binding after 'where'".into());
            }
            Ok(Expr::Let {
                bindings,
                body: Box::new(base_expr),
            })
        })();
        self.leave();
        result
    }

    fn parse_binding_block(&mut self) -> Result<Vec<(String, Vec<String>, Expr)>, String> {
        let braced = matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LBrace));
        if braced {
            self.bump();
        }
        let block_col = self.peek().map_or(self.base_col, |t| t.col);
        let mut bindings = Vec::new();
        while let Some(tok) = self.peek() {
            if braced && tok.kind == TokenKind::RBrace {
                self.bump();
                return Ok(bindings);
            }
            if tok.kind == TokenKind::Semi {
                self.bump();
                continue;
            }
            if matches!(
                tok.kind,
                TokenKind::KwIn | TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket
            ) {
                break;
            }
            if !braced && !bindings.is_empty() && tok.col < block_col {
                break;
            }
            if self.skip_signature((!braced).then_some(block_col)) {
                continue;
            }
            let Some((name, params, after_eq)) = self.try_binding_head() else {
                if !bindings.is_empty() && !braced {
                    break;
                }
                return Err("tidal: expected binding".into());
            };
            self.pos = after_eq;
            let val_layout = if braced { None } else { Some(block_col) };
            let val = self.parse_expr(0, val_layout)?;
            let val = self.parse_where_clause(val)?;
            bindings.push((name, params, val));
        }
        if braced {
            return Err("tidal: expected '}' to close binding block".into());
        }
        Ok(bindings)
    }

    fn parse_stmt_into(&mut self, min_col: usize, out: &mut Vec<Stmt>) -> Result<(), String> {
        self.parse_stmt_with_layout(Some(min_col), out)
    }

    fn parse_stmt_with_layout(
        &mut self,
        layout_col: Option<usize>,
        out: &mut Vec<Stmt>,
    ) -> Result<(), String> {
        if self.skip_signature(layout_col) {
            return Ok(());
        }
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::KwLet)) {
            self.bump(); // 'let'
            let bindings = self.parse_binding_block()?;
            if bindings.is_empty() {
                return Err("tidal: expected binding inside 'let'".into());
            }
            if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::KwIn)) {
                self.bump();
                let body = self.parse_expr(0, layout_col)?;
                let body = self.parse_where_clause(body)?;
                self.count_node()?;
                out.push(Stmt::Expr(Expr::Let {
                    bindings,
                    body: Box::new(body),
                }));
            } else {
                for (name, params, body) in bindings {
                    out.push(Stmt::Bind { name, params, body });
                }
            }
            return Ok(());
        }
        if let Some((name, params, after_eq)) = self.try_binding_head() {
            self.pos = after_eq;
            let body = self.parse_expr(0, layout_col)?;
            let body = self.parse_where_clause(body)?;
            out.push(Stmt::Bind { name, params, body });
        } else {
            let expr = self.parse_expr(0, layout_col)?;
            let expr = self.parse_where_clause(expr)?;
            out.push(Stmt::Expr(expr));
        }
        Ok(())
    }

    fn parse_expr(&mut self, min_prec: u8, layout_col: Option<usize>) -> Result<Expr, String> {
        self.enter()?;
        let res = self.parse_expr_inner(min_prec, layout_col);
        // `e :: Type` reads as `e`: a type changes nothing here.
        if min_prec == 0
            && res.is_ok()
            && self.at_signature_colons()
            && !layout_col.is_some_and(|col| self.is_stmt_boundary(col))
        {
            self.bump();
            self.skip_type(layout_col);
        }
        self.leave();
        res
    }

    fn at_signature_colons(&self) -> bool {
        matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Op(op)) if op == "::")
    }

    /// Skip a type signature, `name :: Type`, which binds nothing.
    fn skip_signature(&mut self, layout_col: Option<usize>) -> bool {
        let signature = matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Ident(_)))
            && matches!(
                self.tokens.get(self.pos + 1).map(|t| &t.kind),
                Some(TokenKind::Op(op)) if op == "::"
            );
        if signature {
            self.bump();
            self.bump();
            self.skip_type(layout_col);
        }
        signature
    }

    /// Skip the type after `::`, up to what ends it: a closing bracket, a
    /// comma, `=`, a keyword, or the next statement.
    fn skip_type(&mut self, layout_col: Option<usize>) {
        let mut depth = 0usize;
        while let Some(token) = self.peek() {
            let (opens, closes, ends) = match token.kind {
                TokenKind::LParen | TokenKind::LBracket => (true, false, false),
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                    (false, true, depth == 0)
                }
                TokenKind::Comma
                | TokenKind::Semi
                | TokenKind::Equals
                | TokenKind::KwIn
                | TokenKind::KwWhere
                | TokenKind::KwThen
                | TokenKind::KwElse => (false, false, depth == 0),
                _ => (false, false, false),
            };
            if ends || (depth == 0 && layout_col.is_some_and(|col| self.is_stmt_boundary(col))) {
                return;
            }
            if opens {
                depth += 1;
            } else if closes {
                depth = depth.saturating_sub(1);
            }
            self.bump();
        }
    }

    fn parse_expr_inner(
        &mut self,
        min_prec: u8,
        layout_col: Option<usize>,
    ) -> Result<Expr, String> {
        let mut left = self.parse_prefix_or_app(layout_col)?;

        loop {
            if let Some(col) = layout_col
                && self.is_stmt_boundary(col)
            {
                break;
            }
            match self.peek().map(|t| &t.kind) {
                Some(TokenKind::Op(op)) => {
                    let Some((prec, assoc)) = operator_info(op) else {
                        break;
                    };
                    if prec < min_prec {
                        break;
                    }
                    // `(0.25 <~)` is a left section: the operator is the
                    // section's, and the bracket around it takes it.
                    if matches!(
                        self.tokens.get(self.pos + 1).map(|t| &t.kind),
                        Some(TokenKind::RParen)
                    ) {
                        break;
                    }
                    let op = op.clone();
                    self.bump();
                    let next_min = match assoc {
                        Assoc::Left => prec + 1,
                        Assoc::Right => prec,
                    };
                    let right = self.parse_expr(next_min, layout_col)?;
                    self.count_node()?;
                    left = Expr::Infix {
                        op,
                        left: Box::new(left),
                        right: Box::new(right),
                    };
                }
                Some(TokenKind::BacktickIdent(name)) => {
                    let prec = 9;
                    if prec < min_prec {
                        break;
                    }
                    let name = name.clone();
                    self.bump();
                    let right = self.parse_expr(prec + 1, layout_col)?;
                    self.count_node()?;
                    self.count_node()?;
                    left = Expr::Apply(
                        Box::new(Expr::Apply(Box::new(Expr::Var(name)), Box::new(left))),
                        Box::new(right),
                    );
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_prefix_or_app(&mut self, layout_col: Option<usize>) -> Result<Expr, String> {
        match self.peek().map(|t| &t.kind) {
            Some(TokenKind::Backslash) => return self.parse_lambda(layout_col),
            Some(TokenKind::KwLet) => return self.parse_let(layout_col),
            Some(TokenKind::KwIf) => return self.parse_if(layout_col),
            Some(TokenKind::KwDo) => return self.parse_do(),
            Some(TokenKind::Op(op)) if op == "-" => {
                self.bump();
                let operand = self.parse_app(layout_col)?;
                self.count_node()?;
                return Ok(match operand {
                    Expr::Number(n) => Expr::Number(-n),
                    other => Expr::Neg(Box::new(other)),
                });
            }
            _ => {}
        }
        self.parse_app(layout_col)
    }

    fn parse_if(&mut self, layout_col: Option<usize>) -> Result<Expr, String> {
        self.bump(); // 'if'
        let cond = self.parse_expr(0, None)?;
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::KwThen)) {
            return Err("tidal: expected 'then' in 'if' expression".into());
        }
        self.bump();
        let then_branch = self.parse_expr(0, None)?;
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::KwElse)) {
            return Err("tidal: expected 'else' in 'if' expression".into());
        }
        self.bump();
        let else_branch = self.parse_expr(0, layout_col)?;
        self.count_node()?;
        Ok(Expr::If {
            cond: Box::new(cond),
            then_branch: Box::new(then_branch),
            else_branch: Box::new(else_branch),
        })
    }

    fn parse_do(&mut self) -> Result<Expr, String> {
        self.bump(); // 'do'
        let mut stmts = Vec::new();
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::LBrace)) {
            self.bump(); // '{'
            while let Some(tok) = self.peek() {
                if tok.kind == TokenKind::RBrace {
                    self.bump();
                    self.count_node()?;
                    return Ok(Expr::Do(stmts));
                }
                if tok.kind == TokenKind::Semi {
                    self.bump();
                    continue;
                }
                self.parse_stmt_with_layout(None, &mut stmts)?;
                while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Semi)) {
                    self.bump();
                }
            }
            return Err("tidal: expected '}' to close 'do' block".into());
        }
        let Some(first) = self.peek() else {
            return Err("tidal: empty 'do' block".into());
        };
        let do_col = first.col;
        while let Some(tok) = self.peek() {
            if tok.kind == TokenKind::Semi {
                self.bump();
                continue;
            }
            if matches!(
                tok.kind,
                TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
                    | TokenKind::Comma
                    | TokenKind::KwIn
                    | TokenKind::KwThen
                    | TokenKind::KwElse
                    | TokenKind::KwWhere
            ) {
                break;
            }
            if !stmts.is_empty() && tok.col < do_col {
                break;
            }
            self.parse_stmt_into(do_col, &mut stmts)?;
            while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Semi)) {
                self.bump();
            }
        }
        if stmts.is_empty() {
            return Err("tidal: empty 'do' block".into());
        }
        self.count_node()?;
        Ok(Expr::Do(stmts))
    }

    fn parse_lambda(&mut self, layout_col: Option<usize>) -> Result<Expr, String> {
        self.bump(); // '\'
        let mut params = Vec::new();
        while let Some(Token {
            kind: TokenKind::Ident(p),
            ..
        }) = self.peek()
        {
            params.push(p.clone());
            self.bump();
        }
        if params.is_empty() {
            return Err("tidal: lambda requires at least one parameter".into());
        }
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Arrow)) {
            return Err("tidal: expected '->' in lambda".into());
        }
        self.bump();
        let body = self.parse_expr(0, layout_col)?;
        self.count_node()?;
        Ok(Expr::Lambda {
            params,
            body: Box::new(body),
        })
    }

    fn parse_let(&mut self, layout_col: Option<usize>) -> Result<Expr, String> {
        self.bump(); // 'let'
        let bindings = self.parse_binding_block()?;
        if bindings.is_empty() {
            return Err("tidal: expected binding inside 'let'".into());
        }
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::KwIn)) {
            return Err("tidal: expected 'in' after 'let' bindings".into());
        }
        self.bump();
        let body = self.parse_expr(0, layout_col)?;
        self.count_node()?;
        Ok(Expr::Let {
            bindings,
            body: Box::new(body),
        })
    }

    fn parse_app(&mut self, layout_col: Option<usize>) -> Result<Expr, String> {
        let mut expr = self.parse_atom()?;
        while self.can_start_atom(layout_col) {
            let arg = self.parse_atom()?;
            self.count_node()?;
            expr = Expr::Apply(Box::new(expr), Box::new(arg));
        }
        Ok(expr)
    }

    fn can_start_atom(&self, layout_col: Option<usize>) -> bool {
        if let Some(col) = layout_col
            && self.is_stmt_boundary(col)
        {
            return false;
        }
        matches!(
            self.peek().map(|t| &t.kind),
            Some(
                TokenKind::Ident(_)
                    | TokenKind::Number(_)
                    | TokenKind::String(_)
                    | TokenKind::LParen
                    | TokenKind::LBracket
            )
        )
    }

    fn parse_atom(&mut self) -> Result<Expr, String> {
        let Some(tok) = self.peek().cloned() else {
            return Err("tidal: unexpected end of expression".into());
        };
        self.count_node()?;
        match tok.kind {
            TokenKind::Number(n) => {
                self.bump();
                let value = n
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| format!("tidal: invalid numeric literal '{n}'"))?;
                Ok(Expr::Number(value))
            }
            TokenKind::String(value) => {
                self.bump();
                Ok(Expr::MiniString {
                    value,
                    byte_start: tok.byte_start,
                })
            }
            TokenKind::Ident(name) => {
                self.bump();
                Ok(Expr::Var(name))
            }
            TokenKind::LParen => self.parse_paren(),
            TokenKind::LBracket => self.parse_list(),
            other => Err(format!("tidal: unexpected token {other:?}")),
        }
    }

    fn parse_paren(&mut self) -> Result<Expr, String> {
        self.bump(); // '('
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
            self.bump();
            return Ok(Expr::Unit);
        }

        // Check `(op)` or right section `(op expr)`.
        // In Haskell, `(- expr)` is always unary negation (not a right section);
        // only `(-)` with nothing following is the subtraction operator function.
        if let Some(Token {
            kind: TokenKind::Op(op),
            ..
        }) = self.peek().cloned()
            && operator_info(&op).is_some()
        {
            let next_is_rparen = matches!(
                self.tokens.get(self.pos + 1).map(|t| &t.kind),
                Some(TokenKind::RParen)
            );
            if op != "-" || next_is_rparen {
                self.bump();
                if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
                    self.bump();
                    return Ok(Expr::OpFn(op));
                }
                let right = self.parse_expr(0, None)?;
                if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
                    return Err("tidal: expected ')' after operator section".into());
                }
                self.bump();
                return Ok(Expr::RightSection {
                    op,
                    right: Box::new(right),
                });
            }
        }

        let inner = self.parse_expr(0, None)?;
        // Check tuple `(a, b, ...)`.
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
            let mut items = vec![inner];
            while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
                self.bump();
                items.push(self.parse_expr(0, None)?);
            }
            if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
                return Err("tidal: expected ')' after tuple".into());
            }
            self.bump();
            self.count_node()?;
            return Ok(Expr::Tuple(items));
        }
        // Check left section `(expr op)`.
        if let Some(Token {
            kind: TokenKind::Op(op),
            ..
        }) = self.peek().cloned()
            && operator_info(&op).is_some()
        {
            self.bump();
            if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
                return Err("tidal: expected ')' after left operator section".into());
            }
            self.bump();
            return Ok(Expr::LeftSection {
                left: Box::new(inner),
                op,
            });
        }
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RParen)) {
            return Err("tidal: expected ')'".into());
        }
        self.bump();
        Ok(inner)
    }

    fn parse_list(&mut self) -> Result<Expr, String> {
        self.bump(); // '['
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBracket)) {
            self.bump();
            return Ok(Expr::List(Vec::new()));
        }
        let first = self.parse_expr(0, None)?;
        if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::DotDot)) {
            self.bump();
            let end = self.parse_expr(0, None)?;
            if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBracket)) {
                return Err("tidal: expected ']' after range".into());
            }
            self.bump();
            return Ok(Expr::Range(Box::new(first), Box::new(end)));
        }
        let mut items = vec![first];
        while matches!(self.peek().map(|t| &t.kind), Some(TokenKind::Comma)) {
            self.bump();
            if matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBracket)) {
                break;
            }
            items.push(self.parse_expr(0, None)?);
        }
        if !matches!(self.peek().map(|t| &t.kind), Some(TokenKind::RBracket)) {
            return Err("tidal: expected ']'".into());
        }
        self.bump();
        Ok(Expr::List(items))
    }
}

/// Mini-notation leaf byte spans inside a Tidal snippet, shifted by `base_offset`.
pub fn tidal_mini_locations(source: &str, base_offset: usize) -> Vec<(usize, usize)> {
    if source.len() > MAX_TIDAL_SOURCE_BYTES {
        return Vec::new();
    }
    let Ok(tokens) = Lexer::new(source).tokenize() else {
        return Vec::new();
    };
    let limit = base_offset.saturating_add(source.len());
    let mut spans = Vec::new();
    for tok in tokens {
        if let TokenKind::String(value) = tok.kind
            && let Ok(leaves) =
                rustel_mini::leaf_locations(&value, base_offset.saturating_add(tok.byte_start + 1))
        {
            for (start, end) in leaves {
                if start < end && end <= limit {
                    spans.push((start, end));
                }
            }
        }
    }
    spans
}

/// A Tidal snippet that does not parse: why, and the byte offset in it
/// where reading stopped, when there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TidalError {
    pub message: String,
    pub offset: Option<usize>,
}

impl std::fmt::Display for TidalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// Parse a bounded Haskell/Tidal snippet into a native Rust AST.
pub fn parse_tidal(source: &str) -> Result<TidalProgram, TidalError> {
    if source.len() > MAX_TIDAL_SOURCE_BYTES {
        return Err(TidalError {
            message: format!("tidal: source exceeds {MAX_TIDAL_SOURCE_BYTES} bytes"),
            offset: None,
        });
    }
    let mut lexer = Lexer::new(source);
    let tokens = lexer.tokenize().map_err(|message| TidalError {
        message,
        offset: Some(lexer.token_start),
    })?;
    if tokens.is_empty() {
        return Ok(TidalProgram { stmts: Vec::new() });
    }
    let mut parser = Parser::new(tokens);
    let stmts = parser.parse_program().map_err(|message| TidalError {
        message,
        offset: parser.stopped_at(),
    })?;
    Ok(TidalProgram { stmts })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deeply_nested_where_clauses_hit_depth_limit_instead_of_overflowing() {
        assert!(parse_tidal("1 where a = 1 where b = 2").is_ok());

        let deep = format!("1{}", " where a = 1".repeat(200));
        let error = parse_tidal(&deep).expect_err("deep where nesting must be rejected");
        assert!(
            error.message.contains("nesting exceeds limit"),
            "unexpected error: {error}"
        );
    }
}
