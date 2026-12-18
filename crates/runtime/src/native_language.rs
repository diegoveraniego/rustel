//! Direct native evaluation seam for non-JavaScript score languages.
//!
//! Languages implemented here compile straight to `rustel_core::Pattern`
//! (and optional tempo / DSP graphs) without routing through `rustel_transpiler`
//! or starting QuickJS in `rustel_jsruntime`.

use rustel_core::Pattern;
use rustel_transpiler::Language;

use crate::RuntimeError;

/// Output of a native non-JavaScript language evaluation.
pub(crate) struct NativeLanguageScore {
    pub(crate) pattern: Pattern,
    pub(crate) has_pattern: bool,
    pub(crate) cps: Option<f64>,
    #[cfg(feature = "supercollider")]
    pub(crate) supercollider: Option<rustel_supercollider::CompiledProgram>,
}

/// Evaluate `source` directly in Rust when `language` has a native non-JS
/// frontend. Returns `None` for languages handled by the Strudel/script path.
pub(crate) fn evaluate(
    source: &str,
    language: Language,
) -> Option<Result<NativeLanguageScore, RuntimeError>> {
    #[cfg(feature = "supercollider")]
    if language == Language::SuperCollider {
        return Some(
            rustel_supercollider::compile(source)
                .map(|mut compiled| {
                    let pattern = std::mem::replace(&mut compiled.pattern, rustel_core::silence());
                    NativeLanguageScore {
                        pattern,
                        has_pattern: compiled.has_pattern,
                        cps: compiled.cps,
                        supercollider: Some(compiled),
                    }
                })
                .map_err(|err| RuntimeError::Message(err.message)),
        );
    }
    let _ = (source, language);
    None
}
