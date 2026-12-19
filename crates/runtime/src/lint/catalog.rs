//! JavaScript name catalogs, setup-call refusals, unknown-call scans, and value-callback checks.

use std::collections::HashSet;

use super::scan::{self, matching_pair, matching_paren};
use super::{LintMode, code_only, global_only_names, known_names, pattern_method_only_names};
/// Names JavaScript itself provides on values, so `.map(` and `Math.floor(`
/// are never questioned.
pub(super) const JAVASCRIPT_METHODS: &[&str] = &[
    "map",
    "filter",
    "forEach",
    "reduce",
    "reduceRight",
    "join",
    "split",
    "slice",
    "splice",
    "concat",
    "includes",
    "indexOf",
    "lastIndexOf",
    "push",
    "pop",
    "shift",
    "unshift",
    "sort",
    "reverse",
    "flat",
    "flatMap",
    "find",
    "findIndex",
    "findLast",
    "some",
    "every",
    "keys",
    "values",
    "entries",
    "toString",
    "toFixed",
    "toPrecision",
    "toUpperCase",
    "toLowerCase",
    "trim",
    "trimStart",
    "trimEnd",
    "replace",
    "replaceAll",
    "charAt",
    "charCodeAt",
    "codePointAt",
    "padStart",
    "padEnd",
    "at",
    "fill",
    "from",
    "of",
    "apply",
    "call",
    "bind",
    "then",
    "catch",
    "finally",
    "repeat",
    "startsWith",
    "endsWith",
    "match",
    "matchAll",
    "test",
    "exec",
    "substring",
    "substr",
    "hasOwnProperty",
    "floor",
    "ceil",
    "round",
    "random",
    "min",
    "max",
    "abs",
    "pow",
    "sqrt",
    "log",
    "log2",
    "log10",
    "sin",
    "cos",
    "tan",
    "atan",
    "atan2",
    "exp",
    "sign",
    "trunc",
    "parse",
    "stringify",
    "assign",
    "freeze",
    "isArray",
    "isInteger",
    "isNaN",
    "isFinite",
    "valueOf",
    "toJSON",
    "get",
    "set",
    "has",
    "add",
    "delete",
    "clear",
    "next",
    "resolve",
    "reject",
    "all",
    "race",
    "now",
];

/// Names JavaScript provides as globals, and the words that only look like
/// a call.
pub(super) const JAVASCRIPT_GLOBALS: &[&str] = &[
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "Number",
    "String",
    "Boolean",
    "Array",
    "Object",
    "Math",
    "JSON",
    "console",
    "setTimeout",
    "setInterval",
    "clearTimeout",
    "clearInterval",
    "Promise",
    "Map",
    "Set",
    "WeakMap",
    "Symbol",
    "Error",
    "TypeError",
    "RangeError",
    "Date",
    "RegExp",
    "require",
    "fetch",
    "print",
    "alert",
    // `window` is an alias of the global object, not a browser API: scores
    // declare helpers with `window.name = …`. There is no `document`; browser
    // UI code is refused here rather than absorbed into a sink that lets it
    // look like it worked.
    "window",
    "eval",
    "if",
    "for",
    "while",
    "function",
    "return",
    "switch",
    "catch",
    "typeof",
    "new",
    "await",
    "async",
    "yield",
    "do",
    "else",
    "try",
    "throw",
    "delete",
    "void",
    "in",
    "of",
    "instanceof",
    "super",
    "this",
    "import",
    "export",
    "class",
    "let",
    "const",
    "var",
    "with",
];

/// The names a setup may not call, however the engine spells them.
#[cfg(not(feature = "hydra"))]
const REFUSED_SETUP_CALLS: &[&str] = &["setcps", "setCps", "setcpm", "setCpm", "midin", "midikeys"];
#[cfg(feature = "hydra")]
const REFUSED_SETUP_CALLS: &[&str] = &[
    "setcps",
    "setCps",
    "setcpm",
    "setCpm",
    "midin",
    "midikeys",
    "initHydra",
    "H",
];

/// Calls a setup file may not make, with the engine's own reason.
///
/// Read from the code alone, like every other check here: a name in a
/// comment or a string is not a call, a method of something else is not
/// this name, and one the setup binds itself is the setup's own function
/// rather than the engine's. A call inside a helper the setup only defines
/// is not made here - it runs when a score calls that helper, where the
/// engine allows it - and one a setup hides behind a helper it does call
/// is still refused by the engine when the setup runs.
pub(super) fn refused_setup_calls(source: &str) -> Vec<(usize, usize, String)> {
    /// Every name and the policy the engine would answer with.
    fn policy(name: &str) -> Option<&'static str> {
        match name {
            "setcps" | "setCps" | "setcpm" | "setCpm" => Some(rustel_jsruntime::TEMPO_SCOPE_POLICY),
            "midin" | "midikeys" => Some(rustel_jsruntime::MIDI_INPUT_SCOPE_POLICY),
            #[cfg(feature = "hydra")]
            "initHydra" | "H" => Some(rustel_jsruntime::HYDRA_SCOPE_POLICY),
            _ => None,
        }
    }

    rustel_transpiler::running_calls(source, REFUSED_SETUP_CALLS)
        .into_iter()
        .filter_map(|(name, span)| {
            policy(&name).map(|policy| {
                (
                    span.start,
                    span.end,
                    format!("`{name}` cannot run in a prebake - {policy}"),
                )
            })
        })
        .collect()
}

/// Writes over a name the engine already answers to, with where the name
/// was written.
///
/// A setup that replaces an engine name is news, not an error: the write is
/// legitimate and kept, and knowing that `window.note = …` changed what
/// every later score means by `note` is the useful part. A score's own
/// writes are restored on its next turn, so it says only that they replace
/// it. `register(...)` is not read here: the engine seals its own names and
/// answers a sealed one with a refusal of its own.
pub(super) fn replaced_engine_names(source: &str, mode: LintMode) -> Vec<(usize, usize, String)> {
    let known = known_names();
    let once = match mode {
        LintMode::Setup => "for every score that follows",
        LintMode::Score => "for the rest of this turn",
    };
    rustel_transpiler::global_writes(source)
        .into_iter()
        .filter(|(name, _)| known.contains(name.as_str()))
        .map(|(name, span)| {
            (
                span.start,
                span.end,
                format!("`{name}` is the engine's own name - this write replaces it {once}"),
            )
        })
        .collect()
}

/// A score's code read for calls: its identifiers, what the score itself
/// declares or defines, and where it calls something. The unknown-call
/// check and the Web-Strudel check both read calls this one way.
pub(super) struct CallSites<'a> {
    source: &'a str,
    /// The source with strings and comments blanked, offsets kept.
    pub(super) code: String,
    pub(super) identifiers: Vec<(usize, usize)>,
    /// Words declared as variables: `const slider = …` is not the engine's
    /// `slider`, and nor is what is called on it.
    pub(super) declared: HashSet<String>,
    /// Words the score defines as a function, class or method.
    pub(super) defined: HashSet<String>,
    /// Words the score mentions without calling them: a const, a
    /// parameter, a key.
    pub(super) mentioned: HashSet<String>,
}

/// One call: `name(…)`, `.name(…)` or the tagged template `` name`…` ``.
pub(super) struct Call<'c> {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) name: &'c str,
    pub(super) method: bool,
}

impl<'a> CallSites<'a> {
    pub(super) fn new(source: &'a str) -> Self {
        let code = code_only(source);
        let bytes = code.as_bytes();
        let mut identifiers = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            if let Some(name) = scan::identifier_at(&code, index) {
                index = name.end;
                identifiers.push((name.start, name.end));
            } else if bytes[index].is_ascii_digit() {
                // `2e3` and `0x1f` must not leave `e3` or `x1f` behind.
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'.')
                {
                    index += 1;
                }
            } else {
                index += 1;
            }
        }
        let mut sites = Self {
            source,
            code,
            identifiers,
            declared: HashSet::new(),
            defined: HashSet::new(),
            mentioned: HashSet::new(),
        };
        for index in 0..sites.identifiers.len() {
            let (start, end) = sites.identifiers[index];
            let name = sites.code[start..end].to_owned();
            if matches!(sites.word_before(start), Some("const" | "let" | "var")) {
                sites.declared.insert(name.clone());
            }
            match sites.open_paren_after(end) {
                // A name with no call parenthesis is mentioned rather than
                // called. A name followed by a backtick is a tagged
                // template, which is a call: `` tidal`c4` `` must not pass a
                // checker that catches `tidal("c4")`.
                None if sites.next_non_space_raw(end) != Some(b'`') => {
                    sites.mentioned.insert(name);
                }
                Some(open) if sites.is_definition(open, start) => {
                    sites.defined.insert(name);
                }
                _ => {}
            }
        }
        sites
    }

    /// Every call that is not a definition, in source order.
    pub(super) fn calls(&self) -> impl Iterator<Item = Call<'_>> {
        self.identifiers.iter().filter_map(|&(start, end)| {
            let called = self.next_non_space(end) == Some(b'(')
                || self.next_non_space_raw(end) == Some(b'`');
            if !called
                || self
                    .open_paren_after(end)
                    .is_some_and(|open| self.is_definition(open, start))
            {
                return None;
            }
            Some(Call {
                start,
                end,
                name: &self.code[start..end],
                method: scan::dot_before(&self.code, start).is_some(),
            })
        })
    }

    /// The receiver of a method call, `receiver.name(`, with its start.
    pub(super) fn receiver(&self, call: &Call<'_>) -> Option<(usize, &str)> {
        let dot = scan::dot_before(&self.code, call.start)?;
        let receiver = scan::name_before(&self.code, dot)?;
        self.identifiers
            .iter()
            .find(|&&(_, end)| end == receiver.end)
            .map(|&(from, to)| (from, &self.code[from..to]))
    }

    fn next_non_space(&self, at: usize) -> Option<u8> {
        self.code
            .as_bytes()
            .get(scan::space_after(&self.code, at))
            .copied()
    }

    /// The same question, asked of the original source. Blanking replaces a
    /// template with spaces, backticks included, so a tag's backtick is not
    /// in `code`. Blanking keeps every byte in place, so the offsets match.
    fn next_non_space_raw(&self, at: usize) -> Option<u8> {
        self.source
            .as_bytes()
            .get(scan::space_after(self.source, at))
            .copied()
    }

    /// The index of the '(' that follows `end`, when one does.
    fn open_paren_after(&self, end: usize) -> Option<usize> {
        let at = scan::space_after(&self.code, end);
        (self.code.as_bytes().get(at) == Some(&b'(')).then_some(at)
    }

    /// A definition rather than a call: `NAME(args) { … }` - the call form
    /// followed by a block - is an ES `function`, a class method, or an
    /// object-literal method, none of which the engine resolves by name.
    /// So is `function NAME(` and `class NAME(`.
    fn is_definition(&self, open: usize, start: usize) -> bool {
        matches!(self.word_before(start), Some("function" | "class"))
            || matching_paren(&self.code, open).is_some_and(|close| {
                self.code
                    .as_bytes()
                    .get(scan::space_after(&self.code, close + 1))
                    == Some(&b'{')
            })
    }

    /// The identifier token ending just before `start`, if any.
    fn word_before(&self, start: usize) -> Option<&str> {
        let end = scan::space_before(&self.code, start);
        self.identifiers
            .iter()
            .find(|&&(_, token_end)| token_end == end)
            .map(|&(from, to)| &self.code[from..to])
    }
}

pub(super) fn unknown_calls(
    source: &str,
    known: &HashSet<String>,
    registered: &HashSet<String>,
) -> Vec<(usize, usize)> {
    let sites = CallSites::new(source);
    // A word the score uses as anything but a call is the score's own,
    // whatever it is called; so is one it defines as a function or method.
    let defined = |name: &str| sites.defined.contains(name) || sites.mentioned.contains(name);
    let declared = |name: &str| sites.declared.contains(name);
    let mut unknown = Vec::new();
    for call in sites.calls() {
        let Call {
            start,
            end,
            name,
            method,
        } = call;
        // `log` is a method on a pattern, not a global. A bare `log(x)`
        // inside a callback throws `log is not defined` in the engine, so
        // the checker reports a method-only name called as a free function.
        if !method
            && pattern_method_only_names().contains(name)
            && !registered.contains(name)
            && !defined(name)
            && !declared(name)
            && !JAVASCRIPT_GLOBALS.contains(&name)
        {
            unknown.push((start, end));
            continue;
        }
        // The mirror image. `trancearp` builds a pattern of its own - the
        // prebake declared it as a global, and so does this engine - so
        // `.trancearp(…)` on a pattern throws `not a function`.
        if method
            && global_only_names().contains(name)
            && !registered.contains(name)
            && !defined(name)
            && !declared(name)
            && !JAVASCRIPT_METHODS.contains(&name)
        {
            unknown.push((start, end));
            continue;
        }
        if known.contains(name)
            || registered.contains(name)
            || JAVASCRIPT_GLOBALS.contains(&name)
            || defined(name)
            || name.starts_with(|c: char| c.is_ascii_uppercase())
        {
            continue;
        }
        if method {
            if JAVASCRIPT_METHODS.contains(&name) {
                continue;
            }
            // `Math.floor(`, `console.log(`, `JSON.parse(`: the receiver is
            // JavaScript's, not the engine's.
            let receiver = sites.receiver(&call);
            // `node.summingNode.gain.setValueAtTime(…)`: the receiver is
            // the whole chain, not the `gain` control that ends it. What
            // an expression carries is not knowable from the text, so
            // nothing is claimed about what may be called on it.
            let chained =
                receiver.is_some_and(|(from, _)| scan::dot_before(&sites.code, from).is_some());
            if chained {
                continue;
            }
            if receiver.is_some_and(|(_, receiver)| {
                JAVASCRIPT_GLOBALS.contains(&receiver)
                    || receiver.starts_with(|c: char| c.is_ascii_uppercase())
                    || declared(receiver)
                    || (defined(receiver)
                        && !known.contains(receiver)
                        && !registered.contains(receiver))
            }) {
                continue;
            }
        }
        unknown.push((start, end));
    }
    unknown
}

/// Callbacks whose argument is a hap *value* (or the hap itself), not a
/// pattern. `every(2, x => x.fast(2))` is a pattern transformer and is
/// valid; `filterValues(x => x.log())` calls a pattern method on a value.
const VALUE_CALLBACKS: &[&str] = &["filterValues", "filterHaps", "fmap", "withValue", "withHap"];

/// The callbacks of [`VALUE_CALLBACKS`] whose argument is the hap itself.
const HAP_CALLBACKS: &[&str] = &["filterHaps", "withHap"];

/// The identifier after `index`, skipping whitespace. It may not start with
/// a digit.
fn ident_at(code: &str, index: usize) -> Option<(usize, usize)> {
    let name = scan::identifier_at(code, scan::space_after(code, index))?;
    Some((name.start, name.end))
}

/// `param.method(` inside a value/hap callback, covering only pattern methods
/// that have no free form. Returns the method's span, the parameter name,
/// and the callee (`filterValues`, …).
pub(super) fn pattern_methods_on_value_callbacks(
    source: &str,
) -> Vec<(usize, usize, String, String)> {
    let code = code_only(source);
    let bytes = code.as_bytes();
    let methods = pattern_method_only_names();
    let mut found = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        // Past the whitespace for good: a string reads as spaces here, so
        // stepping one byte at a time would scan it again at each byte.
        let at = scan::space_after(&code, index);
        let Some(ident) = scan::identifier_at(&code, at) else {
            index = at + 1;
            continue;
        };
        let (start, end) = (ident.start, ident.end);
        let name = &code[start..end];
        index = end;
        if !VALUE_CALLBACKS.contains(&name) {
            continue;
        }
        let open = scan::space_after(&code, end);
        if bytes.get(open) != Some(&b'(') {
            continue;
        }
        let Some(close) = matching_paren(&code, open) else {
            continue;
        };
        let Some((param, body)) = value_callback_param_and_body(&code, open, close) else {
            continue;
        };
        let mut calls = Vec::new();
        scan_param_pattern_methods(&code, &param, body, methods, name, &mut calls);
        // A hap callback may call the methods a hap has, such as `withContext`.
        if HAP_CALLBACKS.contains(&name) {
            calls.retain(|(start, end, ..)| {
                !rustel_jsruntime::hap_method_names().any(|hap| hap == &code[*start..*end])
            });
        }
        found.append(&mut calls);
        index = close.saturating_add(1);
    }
    found
}

/// The parameter a value callback's body is read for, and that body: the
/// name its first parameter opens with (`x` in `x = 1` too), and the block
/// after the head, or for an arrow the expression running to the call's
/// `)` at `close`.
fn value_callback_param_and_body(
    code: &str,
    open: usize,
    close: usize,
) -> Option<(String, std::ops::Range<usize>)> {
    let head = scan::function_head(code, open + 1)?;
    let param = scan::identifier_at(code, head.params.first()?.start)?;
    let index = scan::space_after(code, head.end);
    let body = if code.as_bytes().get(index) == Some(&b'{') {
        index + 1..matching_pair(code, index, b'{', b'}')?
    } else if head.keyword {
        return None;
    } else {
        index..close
    };
    Some((code[param].to_owned(), body))
}

fn scan_param_pattern_methods(
    code: &str,
    param: &str,
    body: std::ops::Range<usize>,
    methods: &HashSet<String>,
    callee: &str,
    found: &mut Vec<(usize, usize, String, String)>,
) {
    let bytes = code.as_bytes();
    let mut index = body.start;
    let end = body.end.min(bytes.len());
    while index < end {
        let at = scan::space_after(code, index);
        let Some(ident) = scan::identifier_at(code, at) else {
            index = at + 1;
            continue;
        };
        let (from, to) = (ident.start, ident.end);
        if from >= end || to > end {
            break;
        }
        index = to;
        if &code[from..to] != param || scan::dot_before(code, from).is_some() {
            continue;
        }
        let dot = scan::space_after(code, to);
        if bytes.get(dot) != Some(&b'.') {
            continue;
        }
        let Some((method_from, method_to)) = ident_at(code, dot + 1) else {
            continue;
        };
        if method_to > end {
            break;
        }
        let method = &code[method_from..method_to];
        let call = scan::space_after(code, method_to);
        if bytes.get(call) != Some(&b'(') {
            continue;
        }
        if methods.contains(method) {
            found.push((method_from, method_to, param.to_owned(), callee.to_owned()));
        }
        index = method_to;
    }
}
