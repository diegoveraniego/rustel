//! Abstract syntax tree for bounded SuperCollider (`sclang`) programs.

use crate::lexer::Span;

#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub statements: Vec<Stmt>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    VarDecl {
        bindings: Vec<(String, Option<Expr>)>,
        span: Span,
    },
    Expr(Expr),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Arg {
    pub name: Option<String>,
    pub value: Expr,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub name: String,
    pub default: Option<Expr>,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Concat,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Dup,
    Compose,
    Assoc,
    ProxyChain,
    Range,
    Coalesce,
    CoalesceCall,
    At,
    Eq,
    Neq,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    Shl,
    Shr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Splat,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    Number(f64),
    String(String),
    Symbol(String),
    Bool(bool),
    Nil,
    Inf,
    Ident(String),
    EnvVar(String),
    Array(Vec<Expr>),
    SteppedRange {
        start: Box<Expr>,
        second: Box<Expr>,
        end: Box<Expr>,
    },
    Event(Vec<(String, Expr)>),
    Block {
        params: Vec<Param>,
        body: Vec<Stmt>,
    },
    Group(Vec<Stmt>),
    Assign {
        target: AssignTarget,
        value: Box<Expr>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    AdverbBinary {
        op: BinOp,
        adverb: char,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Arg>,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        args: Vec<Arg>,
    },
    Index {
        receiver: Box<Expr>,
        index: Box<Expr>,
    },
    ListComp {
        body: Box<Expr>,
        clauses: Vec<CompClause>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum CompClause {
    Bind { name: String, iter: Expr },
    Guard(Expr),
    Let { name: String, value: Expr },
}

#[derive(Clone, Debug, PartialEq)]
pub enum AssignTarget {
    Ident(String),
    EnvVar(String),
    Index {
        receiver: Box<Expr>,
        index: Box<Expr>,
    },
    Prop {
        receiver: Box<Expr>,
        prop: String,
    },
}
