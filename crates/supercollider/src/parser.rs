//! Bounded recursive-descent parser for SuperCollider (`sclang`) syntax.

use crate::ast::{
    Arg, AssignTarget, BinOp, CompClause, Expr, ExprKind, Param, Program, Stmt, UnaryOp,
};
use crate::lexer::{Diagnostic, Span, Token, TokenKind, tokenize};

const MAX_PARSE_DEPTH: usize = 64;
const MAX_EXPR_NODES: usize = 4_096;
const MAX_LIST_COMP_CLAUSES: usize = 32;

pub fn parse(source: &str) -> Result<Program, Diagnostic> {
    let tokens = tokenize(source)?;
    let mut parser = Parser {
        source,
        tokens,
        pos: 0,
        depth: 0,
        expr_nodes: 0,
    };
    let statements = parser.parse_statement_list(None)?;
    if !matches!(parser.peek().kind, TokenKind::Eof) {
        return Err(Diagnostic {
            message: "supercollider: unexpected trailing token".to_owned(),
            offset: Some(parser.peek().span.start),
        });
    }
    Ok(Program { statements })
}

struct Parser<'a> {
    source: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
    expr_nodes: usize,
}

impl Parser<'_> {
    fn has_newline_before_current(&self) -> bool {
        if self.pos == 0 {
            return true;
        }
        let prev_end = self.tokens[self.pos - 1].span.end;
        let next_start = self.peek().span.start;
        self.source
            .get(prev_end..next_start)
            .is_some_and(|gap| gap.contains('\n'))
    }
    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .or_else(|| self.tokens.last())
            .expect("token stream always ends with Eof")
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn enter(&mut self, offset: usize) -> Result<(), Diagnostic> {
        if self.depth >= MAX_PARSE_DEPTH {
            return Err(Diagnostic {
                message: "supercollider: expression nesting exceeds limit".to_owned(),
                offset: Some(offset),
            });
        }
        self.depth += 1;
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    /// Look ahead at nesting depth 0 inside `(...)` for a `,` followed by `..`
    /// before the matching `)`, identifying a stepped range `(start, second..end)`.
    fn looks_like_stepped_range(&self) -> bool {
        if matches!(&self.peek().kind, TokenKind::RParen | TokenKind::Eof)
            || matches!(
                &self.peek().kind,
                TokenKind::Ident(s) if s == "var" || s == "arg"
            )
        {
            return false;
        }
        let mut depth = 0usize;
        let mut seen_comma = false;
        let mut seen_dotdot = false;
        let mut idx = self.pos;
        while let Some(tok) = self.tokens.get(idx) {
            match &tok.kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                TokenKind::RParen => {
                    if depth == 0 {
                        return seen_comma && seen_dotdot;
                    }
                    depth -= 1;
                }
                TokenKind::RBracket | TokenKind::RBrace => {
                    depth = depth.saturating_sub(1);
                }
                TokenKind::Semicolon if depth == 0 => return false,
                TokenKind::Comma if depth == 0 => {
                    if seen_comma {
                        return false;
                    }
                    seen_comma = true;
                }
                TokenKind::DotDot if depth == 0 && seen_comma => {
                    seen_dotdot = true;
                }
                TokenKind::Eof => return false,
                _ => {}
            }
            idx += 1;
        }
        false
    }

    fn parse_statement_list(&mut self, stop: Option<&TokenKind>) -> Result<Vec<Stmt>, Diagnostic> {
        let mut stmts = Vec::new();
        loop {
            while matches!(self.peek().kind, TokenKind::Semicolon) {
                self.advance();
            }
            if matches!(self.peek().kind, TokenKind::Eof) {
                break;
            }
            if let Some(end_kind) = stop
                && &self.peek().kind == end_kind
            {
                break;
            }
            if let Some(destr) = self.try_parse_destructure()? {
                stmts.extend(destr);
            } else {
                stmts.push(self.parse_stmt()?);
            }
            if matches!(self.peek().kind, TokenKind::Semicolon) {
                self.advance();
            } else if let Some(end_kind) = stop {
                if &self.peek().kind == end_kind {
                    break;
                }
                return Err(Diagnostic {
                    message: "supercollider: expected ';' before unexpected token".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            } else if matches!(self.peek().kind, TokenKind::Eof) {
                break;
            } else if self.has_newline_before_current() {
                // Allow newline-separated top-level SC blocks (`( ... )\n( ... )`) and
                // semicolon-free multi-statement inline `scd\`...\`` blocks.
            } else {
                return Err(Diagnostic {
                    message: "supercollider: expected ';' after statement".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
        }
        Ok(stmts)
    }

    fn try_parse_destructure(&mut self) -> Result<Option<Vec<Stmt>>, Diagnostic> {
        if !matches!(self.peek().kind, TokenKind::Hash) {
            return Ok(None);
        }
        // Look ahead for `# ident (, ident)* = expr`
        let mut scan = 1usize;
        let mut targets = Vec::new();
        loop {
            match self.peek_at(scan).map(|t| &t.kind) {
                Some(TokenKind::Ident(n)) => {
                    targets.push(AssignTarget::Ident(n.clone()));
                    scan += 1;
                }
                Some(TokenKind::EnvVar(n)) => {
                    targets.push(AssignTarget::EnvVar(n.clone()));
                    scan += 1;
                }
                _ => return Ok(None),
            }
            match self.peek_at(scan).map(|t| &t.kind) {
                Some(TokenKind::Comma) => {
                    scan += 1;
                }
                Some(TokenKind::Assign) => {
                    break;
                }
                _ => return Ok(None),
            }
        }
        if targets.is_empty() {
            return Ok(None);
        }
        let start = self.advance().span.start; // '#'
        // Each destructured target synthesizes four Expr nodes (Assign, Index, Ident, Number).
        for _ in 0..targets.len() {
            for _ in 0..4 {
                self.count_node(start)?;
            }
        }
        for _ in 0..scan {
            self.advance();
        }
        let rhs = self.parse_expr()?;
        let end = rhs.span.end;
        let span = Span { start, end };
        let tmp_name = format!("__destr_{start}");
        let mut out = Vec::with_capacity(targets.len() + 1);
        out.push(Stmt::VarDecl {
            bindings: vec![(tmp_name.clone(), Some(rhs))],
            span,
        });
        for (i, target) in targets.into_iter().enumerate() {
            out.push(Stmt::Expr(Expr {
                kind: ExprKind::Assign {
                    target,
                    value: Box::new(Expr {
                        kind: ExprKind::Index {
                            receiver: Box::new(Expr {
                                kind: ExprKind::Ident(tmp_name.clone()),
                                span,
                            }),
                            index: Box::new(Expr {
                                kind: ExprKind::Number(i as f64),
                                span,
                            }),
                        },
                        span,
                    }),
                },
                span,
            }));
        }
        Ok(Some(out))
    }

    fn parse_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        if matches!(&self.peek().kind, TokenKind::Ident(name) if name == "var") {
            let start = self.advance().span.start;
            let mut bindings = Vec::new();
            loop {
                let (name, name_span) = self.expect_ident("variable name")?;
                let init = if matches!(self.peek().kind, TokenKind::Assign) {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                let _ = name_span;
                bindings.push((name, init));
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            let end = self.peek().span.start;
            return Ok(Stmt::VarDecl {
                bindings,
                span: Span { start, end },
            });
        }

        Ok(Stmt::Expr(self.parse_expr()?))
    }

    fn count_node(&mut self, offset: usize) -> Result<(), Diagnostic> {
        self.expr_nodes += 1;
        if self.expr_nodes > MAX_EXPR_NODES {
            return Err(Diagnostic {
                message: "supercollider: expression complexity exceeds limit".to_owned(),
                offset: Some(offset),
            });
        }
        Ok(())
    }

    fn parse_expr(&mut self) -> Result<Expr, Diagnostic> {
        let start = self.peek().span.start;
        self.count_node(start)?;
        self.enter(start)?;
        let res = self.parse_assign();
        self.leave();
        res
    }

    const MAX_BINARY_CHAIN: usize = 256;

    fn parse_assign(&mut self) -> Result<Expr, Diagnostic> {
        let left = self.parse_or()?;
        if matches!(self.peek().kind, TokenKind::Assign) {
            let target = match left.kind {
                ExprKind::Ident(name) => AssignTarget::Ident(name),
                ExprKind::EnvVar(name) => AssignTarget::EnvVar(name),
                ExprKind::Index { receiver, index } => AssignTarget::Index { receiver, index },
                ExprKind::MethodCall {
                    receiver,
                    method,
                    args,
                } if args.is_empty() => AssignTarget::Prop {
                    receiver,
                    prop: method,
                },
                _ => {
                    return Err(Diagnostic {
                        message: "supercollider: invalid assignment target".to_owned(),
                        offset: Some(left.span.start),
                    });
                }
            };
            let op_start = self.advance().span.start;
            self.count_node(op_start)?;
            self.enter(op_start)?;
            let value = self.parse_assign();
            self.leave();
            let value = value?;
            let span = Span {
                start: left.span.start,
                end: value.span.end,
            };
            return Ok(Expr {
                kind: ExprKind::Assign {
                    target,
                    value: Box::new(value),
                },
                span,
            });
        }
        Ok(left)
    }

    fn parse_or(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_and()?;
        let mut chain = 0usize;
        while matches!(self.peek().kind, TokenKind::OrOr) {
            chain += 1;
            if chain > Self::MAX_BINARY_CHAIN {
                return Err(Diagnostic {
                    message: "supercollider: expression chain too long".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.count_node(self.peek().span.start)?;
            self.advance();
            let right = self.parse_and()?;
            let span = Span {
                start: expr.span.start,
                end: right.span.end,
            };
            expr = Expr {
                kind: ExprKind::Binary {
                    op: BinOp::Or,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(expr)
    }

    fn parse_and(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_comparison()?;
        let mut chain = 0usize;
        while matches!(self.peek().kind, TokenKind::AndAnd) {
            chain += 1;
            if chain > Self::MAX_BINARY_CHAIN {
                return Err(Diagnostic {
                    message: "supercollider: expression chain too long".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.count_node(self.peek().span.start)?;
            self.advance();
            let right = self.parse_comparison()?;
            let span = Span {
                start: expr.span.start,
                end: right.span.end,
            };
            expr = Expr {
                kind: ExprKind::Binary {
                    op: BinOp::And,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(expr)
    }

    fn parse_comparison(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_range()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek().kind {
                TokenKind::Compose => BinOp::Compose,
                TokenKind::Arrow => BinOp::Assoc,
                TokenKind::ProxyChain => BinOp::ProxyChain,
                TokenKind::Eq => BinOp::Eq,
                TokenKind::Neq => BinOp::Neq,
                TokenKind::Lt => BinOp::Lt,
                TokenKind::Le => BinOp::Le,
                TokenKind::Gt => BinOp::Gt,
                TokenKind::Ge => BinOp::Ge,
                TokenKind::Amp => BinOp::BitAnd,
                TokenKind::Shl => BinOp::Shl,
                TokenKind::Shr => BinOp::Shr,
                TokenKind::Ident(_)
                    if matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::Colon)) =>
                {
                    // SuperCollider infix binary selector (`a gcd: b`, `x > 0 and: { y }`, `a max: b`)
                    chain += 1;
                    if chain > Self::MAX_BINARY_CHAIN {
                        return Err(Diagnostic {
                            message: "supercollider: expression chain too long".to_owned(),
                            offset: Some(self.peek().span.start),
                        });
                    }
                    let sel_tok = self.advance();
                    self.advance(); // consume ':'
                    let method = match sel_tok.kind {
                        TokenKind::Ident(s) => s,
                        _ => unreachable!(),
                    };
                    self.count_node(sel_tok.span.start)?;
                    let right = self.parse_range()?;
                    let span = Span {
                        start: expr.span.start,
                        end: right.span.end,
                    };
                    expr = Expr {
                        kind: ExprKind::MethodCall {
                            receiver: Box::new(expr),
                            method,
                            args: vec![Arg {
                                name: None,
                                span: right.span,
                                value: right,
                            }],
                        },
                        span,
                    };
                    continue;
                }
                _ => break,
            };
            chain += 1;
            if chain > Self::MAX_BINARY_CHAIN {
                return Err(Diagnostic {
                    message: "supercollider: expression chain too long".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.count_node(self.peek().span.start)?;
            self.advance();
            let right = self.parse_range()?;
            let span = Span {
                start: expr.span.start,
                end: right.span.end,
            };
            expr = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(expr)
    }

    fn parse_range(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_additive()?;
        let mut chain = 0usize;
        while matches!(self.peek().kind, TokenKind::DotDot) {
            chain += 1;
            if chain > Self::MAX_BINARY_CHAIN {
                return Err(Diagnostic {
                    message: "supercollider: expression chain too long".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.count_node(self.peek().span.start)?;
            self.advance();
            let right = self.parse_additive()?;
            let span = Span {
                start: expr.span.start,
                end: right.span.end,
            };
            expr = Expr {
                kind: ExprKind::Binary {
                    op: BinOp::Range,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(expr)
    }

    fn try_parse_adverb(&mut self, op_end: usize) -> Option<char> {
        let dot = self.peek();
        if matches!(dot.kind, TokenKind::Dot) && dot.span.start == op_end {
            let dot_end = dot.span.end;
            let next = self.peek_at(1)?;
            if next.span.start != dot_end {
                return None;
            }
            match &next.kind {
                TokenKind::Ident(s) if s.len() == 1 => {
                    let ch = s.chars().next()?;
                    self.advance();
                    self.advance();
                    return Some(ch);
                }
                TokenKind::Number(_) => {
                    let slice = self.source.get(next.span.start..next.span.end)?;
                    if slice.len() == 1 && slice.as_bytes()[0].is_ascii_digit() {
                        let ch = slice.as_bytes()[0] as char;
                        self.advance();
                        self.advance();
                        return Some(ch);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn parse_additive(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_multiplicative()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinOp::Add,
                TokenKind::PlusPlus => BinOp::Concat,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            chain += 1;
            if chain > Self::MAX_BINARY_CHAIN {
                return Err(Diagnostic {
                    message: "supercollider: expression chain too long".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.count_node(self.peek().span.start)?;
            let op_end = self.advance().span.end;
            let adverb = self.try_parse_adverb(op_end);
            let right = self.parse_multiplicative()?;
            let span = Span {
                start: expr.span.start,
                end: right.span.end,
            };
            let kind = match adverb {
                Some(adv) => ExprKind::AdverbBinary {
                    op,
                    adverb: adv,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                None => ExprKind::Binary {
                    op,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
            };
            expr = Expr { kind, span };
        }
        Ok(expr)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_dup()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::Percent => BinOp::Mod,
                TokenKind::Pow => BinOp::Pow,
                _ => break,
            };
            chain += 1;
            if chain > Self::MAX_BINARY_CHAIN {
                return Err(Diagnostic {
                    message: "supercollider: expression chain too long".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.count_node(self.peek().span.start)?;
            let op_end = self.advance().span.end;
            let adverb = self.try_parse_adverb(op_end);
            let right = self.parse_dup()?;
            let span = Span {
                start: expr.span.start,
                end: right.span.end,
            };
            let kind = match adverb {
                Some(adv) => ExprKind::AdverbBinary {
                    op,
                    adverb: adv,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                None => ExprKind::Binary {
                    op,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
            };
            expr = Expr { kind, span };
        }
        Ok(expr)
    }

    fn parse_dup(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_unary()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek().kind {
                TokenKind::Bang => BinOp::Dup,
                TokenKind::Question => BinOp::Coalesce,
                TokenKind::QuestionQuestion => BinOp::CoalesceCall,
                TokenKind::At => BinOp::At,
                _ => break,
            };
            chain += 1;
            if chain > Self::MAX_BINARY_CHAIN {
                return Err(Diagnostic {
                    message: "supercollider: expression chain too long".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.count_node(self.peek().span.start)?;
            self.advance();
            let right = self.parse_unary()?;
            let span = Span {
                start: expr.span.start,
                end: right.span.end,
            };
            expr = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(expr),
                    right: Box::new(right),
                },
                span,
            };
        }
        Ok(expr)
    }

    fn parse_unary(&mut self) -> Result<Expr, Diagnostic> {
        if matches!(self.peek().kind, TokenKind::Minus)
            && !matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::Number(_)))
        {
            let start = self.advance().span.start;
            self.count_node(start)?;
            self.enter(start)?;
            let inner = self.parse_unary();
            self.leave();
            let inner = inner?;
            let span = Span {
                start,
                end: inner.span.end,
            };
            return Ok(Expr {
                kind: ExprKind::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(inner),
                },
                span,
            });
        }
        if matches!(self.peek().kind, TokenKind::Star) {
            let start = self.advance().span.start;
            self.count_node(start)?;
            self.enter(start)?;
            let inner = self.parse_unary();
            self.leave();
            let inner = inner?;
            let span = Span {
                start,
                end: inner.span.end,
            };
            return Ok(Expr {
                kind: ExprKind::Unary {
                    op: UnaryOp::Splat,
                    expr: Box::new(inner),
                },
                span,
            });
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, Diagnostic> {
        let mut expr = self.parse_primary()?;
        let mut chain = 0usize;
        loop {
            match self.peek().kind {
                TokenKind::Dot => {
                    chain += 1;
                    if chain > Self::MAX_BINARY_CHAIN {
                        return Err(Diagnostic {
                            message: "supercollider: expression chain too long".to_owned(),
                            offset: Some(self.peek().span.start),
                        });
                    }
                    self.count_node(self.peek().span.start)?;
                    self.advance();
                    // Shorthand `fn.(args)` is `fn.value(args)` in sclang.
                    if matches!(self.peek().kind, TokenKind::LParen) {
                        let (mut args, mut end) = self.parse_arg_list()?;
                        while matches!(self.peek().kind, TokenKind::LBrace) {
                            let block = self.parse_block()?;
                            end = block.span.end;
                            let span = block.span;
                            args.push(Arg {
                                name: None,
                                value: block,
                                span,
                            });
                        }
                        let span = Span {
                            start: expr.span.start,
                            end,
                        };
                        expr = Expr {
                            kind: ExprKind::MethodCall {
                                receiver: Box::new(expr),
                                method: "value".to_owned(),
                                args,
                            },
                            span,
                        };
                        continue;
                    }
                    let (method, method_span) = self.expect_ident("method name after '.'")?;
                    let (mut args, mut end) = if matches!(self.peek().kind, TokenKind::LParen) {
                        self.parse_arg_list()?
                    } else {
                        (Vec::new(), method_span.end)
                    };
                    // Trailing block arguments: `n.do { ... }`, `cond.if { ... } { ... }`, `n.do #{ ... }`.
                    while matches!(self.peek().kind, TokenKind::LBrace)
                        || (matches!(self.peek().kind, TokenKind::Hash)
                            && matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::LBrace)))
                    {
                        if matches!(self.peek().kind, TokenKind::Hash) {
                            self.advance();
                        }
                        let block = self.parse_block()?;
                        end = block.span.end;
                        let span = block.span;
                        args.push(Arg {
                            name: None,
                            value: block,
                            span,
                        });
                    }
                    let span = Span {
                        start: expr.span.start,
                        end,
                    };
                    expr = Expr {
                        kind: ExprKind::MethodCall {
                            receiver: Box::new(expr),
                            method,
                            args,
                        },
                        span,
                    };
                }
                TokenKind::LParen if matches!(expr.kind, ExprKind::Ident(_)) => {
                    self.count_node(self.peek().span.start)?;
                    let (mut args, mut end) = self.parse_arg_list()?;
                    // Trailing block arguments: `if (cond) { then } { else }`.
                    while matches!(self.peek().kind, TokenKind::LBrace) {
                        let block = self.parse_block()?;
                        end = block.span.end;
                        let span = block.span;
                        args.push(Arg {
                            name: None,
                            value: block,
                            span,
                        });
                    }
                    let span = Span {
                        start: expr.span.start,
                        end,
                    };
                    expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(expr),
                            args,
                        },
                        span,
                    };
                }
                TokenKind::LBrace | TokenKind::Hash
                    if (matches!(self.peek().kind, TokenKind::LBrace)
                        || matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::LBrace)))
                        && matches!(
                            &expr.kind,
                            ExprKind::Ident(n)
                                if matches!(
                                    n.as_str(),
                                    "play"
                                        | "fork"
                                        | "defer"
                                        | "loop"
                                        | "case"
                                        | "while"
                                        | "Routine"
                                        | "Task"
                                        | "Pfunc"
                                        | "Pfuncn"
                                        | "Plazy"
                                        | "Prout"
                                        | "Pspawner"
                                )
                        ) =>
                {
                    let multi_block = matches!(
                        &expr.kind,
                        ExprKind::Ident(n) if matches!(n.as_str(), "case" | "while")
                    );
                    let mut call_args = Vec::new();
                    loop {
                        if matches!(self.peek().kind, TokenKind::Hash)
                            && matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::LBrace))
                        {
                            self.advance();
                        }
                        let block = self.parse_block()?;
                        let arg_span = block.span;
                        call_args.push(Arg {
                            name: None,
                            value: block,
                            span: arg_span,
                        });
                        if !multi_block
                            || call_args.len() >= 32
                            || !(matches!(self.peek().kind, TokenKind::LBrace)
                                || (matches!(self.peek().kind, TokenKind::Hash)
                                    && matches!(
                                        self.peek_at(1).map(|t| &t.kind),
                                        Some(TokenKind::LBrace)
                                    )))
                        {
                            break;
                        }
                    }
                    let end_span = call_args.last().map_or(expr.span.end, |a| a.span.end);
                    let span = Span {
                        start: expr.span.start,
                        end: end_span,
                    };
                    expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(expr),
                            args: call_args,
                        },
                        span,
                    };
                }
                TokenKind::LBracket => {
                    if matches!(
                        &expr.kind,
                        ExprKind::Ident(n)
                            if matches!(
                                n.as_str(),
                                "FloatArray"
                                    | "DoubleArray"
                                    | "Int8Array"
                                    | "Int16Array"
                                    | "Int32Array"
                                    | "Signal"
                                    | "Wavetable"
                                    | "List"
                                    | "Array"
                                    | "SymbolArray"
                                    | "Set"
                                    | "IdentitySet"
                                    | "Bag"
                                    | "IdentityBag"
                                    | "LinkedList"
                                    | "Order"
                                    | "Dictionary"
                                    | "IdentityDictionary"
                                    | "Event"
                            )
                    ) {
                        let is_dict = matches!(
                            &expr.kind,
                            ExprKind::Ident(n)
                                if matches!(n.as_str(), "Dictionary" | "IdentityDictionary" | "Event")
                        );
                        let is_set = matches!(
                            &expr.kind,
                            ExprKind::Ident(n)
                                if matches!(n.as_str(), "Set" | "IdentitySet")
                        );
                        let arr = self.parse_primary()?;
                        let span = Span {
                            start: expr.span.start,
                            end: arr.span.end,
                        };
                        let kind = if is_dict && let ExprKind::Array(items) = arr.kind {
                            let all_non_assoc = !items.iter().any(|it| {
                                matches!(
                                    it.kind,
                                    ExprKind::Binary {
                                        op: BinOp::Assoc,
                                        ..
                                    }
                                )
                            });
                            if all_non_assoc && !items.is_empty() && items.len().is_multiple_of(2) {
                                // `Dictionary[a: 1, b: 2]` parses as alternating key/value items.
                                ExprKind::MethodCall {
                                    receiver: Box::new(expr),
                                    method: "newFrom".to_owned(),
                                    args: vec![Arg {
                                        name: None,
                                        span: arr.span,
                                        value: Expr {
                                            kind: ExprKind::Array(items),
                                            span: arr.span,
                                        },
                                    }],
                                }
                            } else {
                                let mut entries = Vec::with_capacity(items.len());
                                for item in items {
                                    if let ExprKind::Binary {
                                        op: BinOp::Assoc,
                                        left,
                                        right,
                                    } = item.kind
                                    {
                                        let key = match left.kind {
                                            ExprKind::Symbol(s)
                                            | ExprKind::String(s)
                                            | ExprKind::Ident(s) => s,
                                            _ => {
                                                return Err(Diagnostic {
                                                    message: "supercollider: dictionary literal keys must be symbols, strings, or identifiers".to_owned(),
                                                    offset: Some(left.span.start),
                                                });
                                            }
                                        };
                                        entries.push((key, *right));
                                    } else {
                                        return Err(Diagnostic {
                                            message: "supercollider: dictionary literal entries must use `key -> value` or `key: value`".to_owned(),
                                            offset: Some(item.span.start),
                                        });
                                    }
                                }
                                ExprKind::Event(entries)
                            }
                        } else if is_set {
                            ExprKind::MethodCall {
                                receiver: Box::new(expr),
                                method: "newFrom".to_owned(),
                                args: vec![Arg {
                                    name: None,
                                    span: arr.span,
                                    value: arr,
                                }],
                            }
                        } else {
                            arr.kind
                        };
                        expr = Expr { kind, span };
                        continue;
                    }
                    chain += 1;
                    if chain > Self::MAX_BINARY_CHAIN {
                        return Err(Diagnostic {
                            message: "supercollider: expression chain too long".to_owned(),
                            offset: Some(self.peek().span.start),
                        });
                    }
                    self.count_node(self.peek().span.start)?;
                    self.advance();
                    let index = self.parse_expr()?;
                    if !matches!(self.peek().kind, TokenKind::RBracket) {
                        return Err(Diagnostic {
                            message: "supercollider: expected ']' after index".to_owned(),
                            offset: Some(self.peek().span.start),
                        });
                    }
                    let close = self.advance();
                    let span = Span {
                        start: expr.span.start,
                        end: close.span.end,
                    };
                    expr = Expr {
                        kind: ExprKind::Index {
                            receiver: Box::new(expr),
                            index: Box::new(index),
                        },
                        span,
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_arg_list(&mut self) -> Result<(Vec<Arg>, usize), Diagnostic> {
        let open = self.advance();
        debug_assert_eq!(open.kind, TokenKind::LParen);
        let mut args = Vec::new();
        while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
            let arg_start = self.peek().span.start;
            let named = matches!(self.peek().kind, TokenKind::Ident(_))
                && matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::Colon));
            let (name, value) = if named {
                let (key, _) = self.expect_ident("keyword argument")?;
                self.advance(); // ':'
                (Some(key), self.parse_expr()?)
            } else {
                (None, self.parse_expr()?)
            };
            let span = Span {
                start: arg_start,
                end: value.span.end,
            };
            args.push(Arg { name, value, span });
            if matches!(self.peek().kind, TokenKind::Comma) {
                self.advance();
            } else {
                while matches!(self.peek().kind, TokenKind::Semicolon) {
                    self.advance();
                }
                break;
            }
        }
        if !matches!(self.peek().kind, TokenKind::RParen) {
            return Err(Diagnostic {
                message: "supercollider: expected ')' to close argument list".to_owned(),
                offset: Some(self.peek().span.start),
            });
        }
        let close = self.advance();
        Ok((args, close.span.end))
    }

    fn parse_primary(&mut self) -> Result<Expr, Diagnostic> {
        let tok = self.peek().clone();
        // Negative numeric literal binds tighter than postfix methods (`-23.dbamp`).
        if matches!(tok.kind, TokenKind::Minus)
            && matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::Number(_)))
        {
            self.advance();
            let num = self.advance();
            if let TokenKind::Number(n) = num.kind {
                // Negate the base degree before applying a trailing accidental (`-2b` -> `-2.1`,
                // `-2s` -> `-1.9`) so flats/sharps keep their musical sign.
                let signed = self
                    .source
                    .get(num.span.start..num.span.end)
                    .and_then(|slice| {
                        let acc = slice
                            .as_bytes()
                            .last()
                            .copied()
                            .filter(|&c| c == b'b' || c == b's')?;
                        let base_str = slice.trim_end_matches(acc as char);
                        if base_str.contains(['.', 'e', 'E']) {
                            return None;
                        }
                        let acc_count = slice.len() - base_str.len();
                        if !(1..=4).contains(&acc_count) {
                            return None;
                        }
                        let base = base_str.parse::<f64>().ok()?;
                        let delta = 0.1 * acc_count as f64;
                        Some(if acc == b'b' {
                            -base - delta
                        } else {
                            -base + delta
                        })
                    })
                    .unwrap_or(-n);
                return Ok(Expr {
                    kind: ExprKind::Number(signed),
                    span: Span {
                        start: tok.span.start,
                        end: num.span.end,
                    },
                });
            }
        }
        match tok.kind {
            TokenKind::Number(n) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Number(n),
                    span: tok.span,
                })
            }
            TokenKind::String(s) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::String(s),
                    span: tok.span,
                })
            }
            TokenKind::Symbol(s) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Symbol(s),
                    span: tok.span,
                })
            }
            TokenKind::EnvVar(name) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::EnvVar(name),
                    span: tok.span,
                })
            }
            TokenKind::Backtick => {
                self.advance();
                self.count_node(tok.span.start)?;
                self.count_node(tok.span.start)?;
                self.enter(tok.span.start)?;
                let inner = self.parse_primary();
                self.leave();
                let inner = inner?;
                let end = inner.span.end;
                Ok(Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(Expr {
                            kind: ExprKind::Ident("Ref".to_owned()),
                            span: tok.span,
                        }),
                        args: vec![Arg {
                            name: None,
                            value: inner,
                            span: Span {
                                start: tok.span.start,
                                end,
                            },
                        }],
                    },
                    span: Span {
                        start: tok.span.start,
                        end,
                    },
                })
            }
            TokenKind::Hash => {
                self.advance();
                self.enter(tok.span.start)?;
                let inner = self.parse_primary();
                self.leave();
                inner
            }
            TokenKind::Ident(name) => {
                self.advance();
                let kind = match name.as_str() {
                    "true" => ExprKind::Bool(true),
                    "false" => ExprKind::Bool(false),
                    "nil" => ExprKind::Nil,
                    "inf" => ExprKind::Inf,
                    _ => ExprKind::Ident(name),
                };
                Ok(Expr {
                    kind,
                    span: tok.span,
                })
            }
            TokenKind::LBracket => {
                self.advance();
                let mut items = Vec::new();
                while !matches!(self.peek().kind, TokenKind::RBracket | TokenKind::Eof) {
                    // Key-value pair syntax in arrays: `[instrument: \acid, amp: 0.2]`.
                    let is_kv = matches!(self.peek().kind, TokenKind::Ident(_))
                        && matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::Colon));
                    if is_kv {
                        let (key, key_span) = self.expect_ident("array key")?;
                        self.advance(); // ':'
                        items.push(Expr {
                            kind: ExprKind::Symbol(key),
                            span: key_span,
                        });
                        items.push(self.parse_expr()?);
                    } else {
                        items.push(self.parse_expr()?);
                    }
                    if matches!(self.peek().kind, TokenKind::Comma) {
                        self.advance();
                    } else {
                        break;
                    }
                }
                if !matches!(self.peek().kind, TokenKind::RBracket) {
                    return Err(Diagnostic {
                        message: "supercollider: expected ']' to close array".to_owned(),
                        offset: Some(self.peek().span.start),
                    });
                }
                let close = self.advance();
                Ok(Expr {
                    kind: ExprKind::Array(items),
                    span: Span {
                        start: tok.span.start,
                        end: close.span.end,
                    },
                })
            }
            TokenKind::LBrace => self.parse_block(),
            TokenKind::LParen => {
                self.advance();
                // Event literal `(freq: 440, dur: 0.5, amp: 0.2)`.
                let is_event = matches!(self.peek().kind, TokenKind::Ident(_))
                    && matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::Colon));
                if is_event {
                    let mut entries = Vec::new();
                    while !matches!(self.peek().kind, TokenKind::RParen | TokenKind::Eof) {
                        let (key, _) = self.expect_ident("event key")?;
                        if !matches!(self.peek().kind, TokenKind::Colon) {
                            return Err(Diagnostic {
                                message: "supercollider: expected ':' in event literal".to_owned(),
                                offset: Some(self.peek().span.start),
                            });
                        }
                        self.advance();
                        let val = self.parse_expr()?;
                        entries.push((key, val));
                        if matches!(self.peek().kind, TokenKind::Comma) {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    if !matches!(self.peek().kind, TokenKind::RParen) {
                        return Err(Diagnostic {
                            message: "supercollider: expected ')' to close event literal"
                                .to_owned(),
                            offset: Some(self.peek().span.start),
                        });
                    }
                    let close = self.advance();
                    return Ok(Expr {
                        kind: ExprKind::Event(entries),
                        span: Span {
                            start: tok.span.start,
                            end: close.span.end,
                        },
                    });
                }
                // Stepped arithmetic series `(start, second..end)`, e.g. `(0, 2..14)`.
                // Decide via O(n) token lookahead at paren depth 0 so grouping parens never
                // backtrack exponentially.
                if self.looks_like_stepped_range() {
                    let first = self.parse_expr()?;
                    if matches!(self.peek().kind, TokenKind::Comma) {
                        self.advance();
                        let second_range = self.parse_expr()?;
                        if let ExprKind::Binary {
                            op: BinOp::Range,
                            left: second,
                            right: end,
                        } = second_range.kind
                            && matches!(self.peek().kind, TokenKind::RParen)
                        {
                            let close = self.advance();
                            return Ok(Expr {
                                kind: ExprKind::SteppedRange {
                                    start: Box::new(first),
                                    second,
                                    end,
                                },
                                span: Span {
                                    start: tok.span.start,
                                    end: close.span.end,
                                },
                            });
                        }
                    }
                    return Err(Diagnostic {
                        message: "supercollider: invalid stepped range syntax".to_owned(),
                        offset: Some(tok.span.start),
                    });
                }
                let body = self.parse_statement_list(Some(&TokenKind::RParen))?;
                if !matches!(self.peek().kind, TokenKind::RParen) {
                    return Err(Diagnostic {
                        message: "supercollider: expected ')' to close group".to_owned(),
                        offset: Some(self.peek().span.start),
                    });
                }
                let close = self.advance();
                Ok(Expr {
                    kind: ExprKind::Group(body),
                    span: Span {
                        start: tok.span.start,
                        end: close.span.end,
                    },
                })
            }
            _ => Err(Diagnostic {
                message: "supercollider: expected expression".to_owned(),
                offset: Some(tok.span.start),
            }),
        }
    }

    fn parse_block(&mut self) -> Result<Expr, Diagnostic> {
        let open = self.advance();
        debug_assert_eq!(open.kind, TokenKind::LBrace);
        self.count_node(open.span.start)?;

        // List comprehension: `{: expr, a <- (0..2), b <- (0..2), :: guard }`
        if matches!(self.peek().kind, TokenKind::Colon) {
            self.advance();
            let body = self.parse_expr()?;
            let mut clauses = Vec::new();
            while matches!(self.peek().kind, TokenKind::Comma) {
                self.advance();
                if matches!(self.peek().kind, TokenKind::RBrace | TokenKind::Eof) {
                    break;
                }
                if clauses.len() >= MAX_LIST_COMP_CLAUSES {
                    return Err(Diagnostic {
                        message: "supercollider: list comprehension clause limit exceeded"
                            .to_owned(),
                        offset: Some(self.peek().span.start),
                    });
                }
                if matches!(self.peek().kind, TokenKind::ColonColon) {
                    self.advance();
                    clauses.push(CompClause::Guard(self.parse_expr()?));
                } else if matches!(&self.peek().kind, TokenKind::Ident(w) if w == "var") {
                    self.advance();
                    let (name, _) = self.expect_ident("comprehension variable")?;
                    if matches!(self.peek().kind, TokenKind::Assign) {
                        self.advance();
                        let value = self.parse_expr()?;
                        clauses.push(CompClause::Let { name, value });
                    }
                } else if let TokenKind::Ident(name) = self.peek().kind.clone()
                    && matches!(self.peek_at(1).map(|t| &t.kind), Some(TokenKind::LeftArrow))
                {
                    self.advance();
                    self.advance();
                    let iter = self.parse_expr()?;
                    clauses.push(CompClause::Bind { name, iter });
                } else {
                    clauses.push(CompClause::Guard(self.parse_expr()?));
                }
            }
            if !matches!(self.peek().kind, TokenKind::RBrace) {
                return Err(Diagnostic {
                    message: "supercollider: expected '}' to close list comprehension".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            let close = self.advance();
            return Ok(Expr {
                kind: ExprKind::ListComp {
                    body: Box::new(body),
                    clauses,
                },
                span: Span {
                    start: open.span.start,
                    end: close.span.end,
                },
            });
        }

        let mut params = Vec::new();

        // Pipe parameter list: { |freq = 440, amp = 0.2| ... } (including empty `{ || ... }`).
        if matches!(self.peek().kind, TokenKind::OrOr) {
            self.advance();
        } else if matches!(self.peek().kind, TokenKind::Pipe) {
            self.advance();
            while !matches!(self.peek().kind, TokenKind::Pipe | TokenKind::Eof) {
                let p_start = self.peek().span.start;
                if matches!(self.peek().kind, TokenKind::Ellipsis) {
                    self.advance();
                }
                let (name, name_span) = self.expect_ident("parameter name")?;
                let default = if matches!(self.peek().kind, TokenKind::Assign) {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                let p_end = default.as_ref().map_or(name_span.end, |e| e.span.end);
                params.push(Param {
                    name,
                    default,
                    span: Span {
                        start: p_start,
                        end: p_end,
                    },
                });
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                } else if matches!(self.peek().kind, TokenKind::Pipe | TokenKind::Eof) {
                    break;
                }
            }
            if !matches!(self.peek().kind, TokenKind::Pipe) {
                return Err(Diagnostic {
                    message: "supercollider: expected '|' to close parameter list".to_owned(),
                    offset: Some(self.peek().span.start),
                });
            }
            self.advance();
        } else if matches!(&self.peek().kind, TokenKind::Ident(word) if word == "arg") {
            // `arg freq = 440, amp = 0.2;`
            self.advance();
            while !matches!(
                self.peek().kind,
                TokenKind::Semicolon | TokenKind::RBrace | TokenKind::Eof
            ) {
                let p_start = self.peek().span.start;
                if matches!(self.peek().kind, TokenKind::Ellipsis) {
                    self.advance();
                }
                let (name, name_span) = self.expect_ident("argument name")?;
                let default = if matches!(self.peek().kind, TokenKind::Assign) {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                let p_end = default.as_ref().map_or(name_span.end, |e| e.span.end);
                params.push(Param {
                    name,
                    default,
                    span: Span {
                        start: p_start,
                        end: p_end,
                    },
                });
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            if matches!(self.peek().kind, TokenKind::Semicolon) {
                self.advance();
            }
        }

        let body = self.parse_statement_list(Some(&TokenKind::RBrace))?;
        if !matches!(self.peek().kind, TokenKind::RBrace) {
            return Err(Diagnostic {
                message: "supercollider: expected '}' to close function block".to_owned(),
                offset: Some(self.peek().span.start),
            });
        }
        let close = self.advance();
        Ok(Expr {
            kind: ExprKind::Block { params, body },
            span: Span {
                start: open.span.start,
                end: close.span.end,
            },
        })
    }

    fn expect_ident(&mut self, what: &str) -> Result<(String, Span), Diagnostic> {
        let tok = self.peek().clone();
        if let TokenKind::Ident(name) = tok.kind {
            self.advance();
            Ok((name, tok.span))
        } else {
            Err(Diagnostic {
                message: format!("supercollider: expected {what}"),
                offset: Some(tok.span.start),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthdef_and_pbind() {
        let src = r#"
            SynthDef(\acid, { |freq = 220, amp = 0.25|
                var sig = RLPF.ar(Saw.ar(freq), 1200, 0.3);
                var env = EnvGen.kr(Env.perc(0.01, 0.35), doneAction: 2);
                Out.ar(0, Pan2.ar(sig * env * amp, 0));
            }).add;

            Pbind(
                \instrument, \acid,
                \midinote, Pseq([48, 55, 60], inf),
                \dur, 0.25
            ).play;
        "#;
        let program = parse(src).expect("parse");
        assert_eq!(program.statements.len(), 2);
    }

    #[test]
    fn parses_arg_style_block_and_dup_operator() {
        let src = "{ arg freq = 330; SinOsc.ar(freq) * 0.2 ! 2 }.play";
        let program = parse(src).expect("parse");
        assert_eq!(program.statements.len(), 1);
    }

    #[test]
    fn parses_gabber_example() {
        let src = r#"(
SynthDef(\gabberkick, {
    var snd, freq, high, lfo;
    freq = \freq.kr(440) * (Env.perc(0.001, 0.08, curve: -1).ar * 48 * \bend.kr(1)).midiratio;
    snd = Saw.ar(freq);
    snd = (snd * 100).tanh + ((snd.sign - snd) * -8.dbamp);
    high = HPF.ar(snd, 300);
    lfo = SinOsc.ar(8, [0, 0.5pi]).range(0, 0.01);
    high = high.dup(2) + (DelayC.ar(high, 0.01, lfo) * -2.dbamp);
    snd = LPF.ar(snd, 100).dup(2) + high;
    snd = RLPF.ar(snd, 7000, 2);
    snd = BPeakEQ.ar(snd, \ffreq.kr(3000) * XLine.kr(1, 0.8, 0.3), 0.5, 15);
    snd = snd * Env.asr(0.001, 1, 0.05).ar(2, \gate.kr(1));
    Out.ar(\out.kr(0), snd * \amp.kr(0.1));
}).add;
)
(
var durations;
durations = [1, 1, 1, 1, 3/4, 1/4, 1/2, 3/4, 1/4, 1/2];
Ppar([
    Pbind(*[
        instrument: \gabberkick,
        amp: -23.dbamp,
        freq: 60,
        legato: 0.8,
        ffreq: Pseq((0..(durations.size * 4 - 1)).normalize, inf).linexp(0, 1, 100, 4000),
        dur: Pseq(durations, inf),
        bend: Pfuncn({ |x| if(x < (1/2), 0.4, 1) }, inf) <> Pkey(\dur),
    ]),
]).play(TempoClock(210 / 60));
)"#;
        if let Err(err) = parse(src) {
            let off = err.offset.unwrap_or(0);
            let ctx = &src[off.saturating_sub(20)..(off + 40).min(src.len())];
            panic!("parse failed at {off}: {} near {ctx:?}", err.message);
        }
    }

    #[test]
    fn rejects_deep_assignment_unary_and_binary_chains() {
        let assigns = format!("{}1", "a=".repeat(200));
        assert!(parse(&assigns).is_err());
        let unaries = format!("{}a", "-".repeat(200));
        assert!(parse(&unaries).is_err());
        let splats = format!("{}a", "*".repeat(200));
        assert!(parse(&splats).is_err());
        let adds = format!("{}1", "1+".repeat(300));
        assert!(parse(&adds).is_err());
        let postfix = format!("a{}", ".b".repeat(300));
        assert!(parse(&postfix).is_err());
        let mut nested = String::from("1");
        for _ in 0..25 {
            nested = format!("({}{nested})", "1+".repeat(200));
        }
        assert!(parse(&nested).is_err());
    }

    #[test]
    fn rejects_deep_ref_hash_and_list_comp_clauses() {
        let ticks = format!("{}1", "`".repeat(200));
        assert!(parse(&ticks).is_err());
        let hashes = "#".repeat(200);
        assert!(parse(&hashes).is_err());
        let comp = format!("{{: 1{}}}", ", var a = 1".repeat(64));
        assert!(parse(&comp).is_err());
        // Empty pipe params and logical vs comparison precedence parse cleanly.
        assert!(parse("{ || 1 < 2 && 3 < 4 }").is_ok());
    }
}
