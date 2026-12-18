//! The language a whole score is written in, named by its file extension.

use std::path::Path;

/// The language of a score's text. The host knows it from the score's file
/// extension: `.strudel` is Strudel, `.mini` is mini-notation, `.mondo` is
/// Mondo and `.tidal` is Tidal.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Language {
    #[default]
    Strudel,
    /// The whole text is one mini-notation pattern of sounds, as if it were
    /// the argument of `s("...")`.
    Mini,
    /// The whole text is one Mondo program, as if it were the body of
    /// ``mondo`...` ``.
    Mondo,
    /// The whole text is one Tidal program, as if it were the body of
    /// ``tidal`...` ``.
    Tidal,
    /// The whole text is one SuperCollider (`sclang`) program, as if it were
    /// the body of ``sc`...` ``.
    #[cfg(feature = "supercollider")]
    SuperCollider,
}

impl Language {
    /// Every language, in the order a host offers them.
    #[cfg(not(feature = "supercollider"))]
    pub const ALL: [Self; 4] = [Self::Strudel, Self::Mondo, Self::Tidal, Self::Mini];

    /// Every language, in the order a host offers them.
    #[cfg(feature = "supercollider")]
    pub const ALL: [Self; 5] = [
        Self::Strudel,
        Self::Mondo,
        Self::Tidal,
        Self::Mini,
        Self::SuperCollider,
    ];

    /// The language of a score file, whatever the case of its extension,
    /// or `None` for a file with another extension.
    pub fn of_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?;
        Self::ALL
            .iter()
            .copied()
            .find(|language| extension.eq_ignore_ascii_case(language.extension()))
    }

    /// The file extension of a score in this language, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Strudel => "strudel",
            Self::Mini => "mini",
            Self::Mondo => "mondo",
            Self::Tidal => "tidal",
            #[cfg(feature = "supercollider")]
            Self::SuperCollider => "scd",
        }
    }

    /// The name a person reads.
    pub fn label(self) -> &'static str {
        match self {
            Self::Strudel => "Strudel",
            Self::Mini => "Mini",
            Self::Mondo => "Mondo",
            Self::Tidal => "Tidal",
            #[cfg(feature = "supercollider")]
            Self::SuperCollider => "SuperCollider",
        }
    }

    /// `source` as a Strudel score that plays the same, for a host with no
    /// file extension to say the language, such as strudel.cc.
    pub fn as_strudel(self, source: &str) -> String {
        match self {
            Self::Strudel => source.to_owned(),
            Self::Mini => format!("s(`\n{}\n`)", template_body(source)),
            Self::Mondo => tagged_or_call("mondo", source),
            Self::Tidal => tagged_or_call("tidal", source),
            #[cfg(feature = "supercollider")]
            Self::SuperCollider => tagged_or_call("supercollider", source),
        }
    }
}

/// A language by the name of its extension: `strudel`, `mini`, `mondo`,
/// `tidal`, or (with the `supercollider` feature) `scd`.
impl std::str::FromStr for Language {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|language| language.extension() == name)
            .ok_or_else(|| {
                let names: Vec<_> = Self::ALL
                    .iter()
                    .map(|language| language.extension())
                    .collect();
                format!(
                    "unknown language {name:?}; expected one of {}",
                    names.join(", ")
                )
            })
    }
}

/// `source` escaped for the body of a cooked JavaScript template literal.
fn template_body(source: &str) -> String {
    let mut escaped = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '`' => escaped.push_str("\\`"),
            '$' if chars.peek() == Some(&'{') => escaped.push_str("\\$"),
            '\r' => escaped.push_str("\\r"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

/// Emit a tagged template when `source` contains no characters whose raw and
/// cooked template semantics diverge, and a single-quoted JS string call
/// otherwise so mini-notation rewriting leaves the string literal verbatim.
fn tagged_or_call(tag: &str, source: &str) -> String {
    if source.contains(['\\', '`', '\r']) || source.contains("${") {
        format!("{tag}({})", js_single_quoted(source))
    } else {
        format!("{tag}`\n{source}\n`")
    }
}

fn js_single_quoted(source: &str) -> String {
    let mut out = String::with_capacity(source.len() + 2);
    out.push('\'');
    for ch in source.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_language_parses_from_its_extension() {
        assert_eq!("mini".parse(), Ok(Language::Mini));
        assert!("js".parse::<Language>().is_err());
    }

    #[test]
    fn a_mondo_or_tidal_score_exports_as_a_tagged_template() {
        assert_eq!(
            Language::Mondo.as_strudel("s [bd sd]"),
            "mondo`\ns [bd sd]\n`"
        );
        assert_eq!(
            Language::Tidal.as_strudel("d1 $ s \"bd\""),
            "tidal`\nd1 $ s \"bd\"\n`"
        );
    }

    #[test]
    fn a_score_file_is_named_by_its_extension_in_any_case() {
        assert_eq!(
            Language::of_path(Path::new("a/beat.mondo")),
            Some(Language::Mondo)
        );
        assert_eq!(
            Language::of_path(Path::new("Beat.STRUDEL")),
            Some(Language::Strudel)
        );
        assert_eq!(Language::of_path(Path::new("beat.js")), None);
    }

    #[test]
    fn as_strudel_preserves_backslashes_backticks_and_interpolations() {
        let mini_src = "bd \\`sd \\${x}\r\\u0041\\";
        let mini = Language::Mini.as_strudel(mini_src);
        let mini_inner = mini
            .strip_prefix("s(`\n")
            .and_then(|s| s.strip_suffix("\n`)"))
            .expect("mini template");
        assert_eq!(crate::decode(mini_inner, true).as_deref(), Ok(mini_src));

        let tidal_src = "2 `fast` s \"bd\" \\'\\${x}\r\n";
        let tidal = Language::Tidal.as_strudel(tidal_src);
        let tidal_inner = tidal
            .strip_prefix("tidal('")
            .and_then(|s| s.strip_suffix("')"))
            .expect("tidal single-quoted call");
        assert_eq!(crate::decode(tidal_inner, false).as_deref(), Ok(tidal_src));

        let mondo_src = "s bd # note `c3` \\${y}";
        let mondo = Language::Mondo.as_strudel(mondo_src);
        let mondo_inner = mondo
            .strip_prefix("mondo('")
            .and_then(|s| s.strip_suffix("')"))
            .expect("mondo single-quoted call");
        assert_eq!(crate::decode(mondo_inner, false).as_deref(), Ok(mondo_src));

        #[cfg(feature = "supercollider")]
        {
            let sc_src = "SynthDef(\\bell, { `[[440]] }).add; \\`\\${z}";
            let sc = Language::SuperCollider.as_strudel(sc_src);
            let sc_inner = sc
                .strip_prefix("supercollider('")
                .and_then(|s| s.strip_suffix("')"))
                .expect("supercollider single-quoted call");
            assert_eq!(crate::decode(sc_inner, false).as_deref(), Ok(sc_src));
        }
    }
}
