//! Analyzer v1. The index side is an expression of ClickHouse ([`SQL`]), the query side is [`tokens`]: the same steps
//! with the same character classes, so a query finds what the index holds.

use std::sync::LazyLock;

use icu_normalizer::ComposingNormalizerBorrowed;
use regex::Regex;

/// The code points of the property `Extended_Pictographic`, as in `emoji-data.txt` of Unicode 16.0: RE2 has no name for
/// this class.
const EMOJI: &str = concat!(
    r"\x{A9}\x{AE}\x{203C}\x{2049}\x{2122}\x{2139}\x{2194}-\x{2199}\x{21A9}-\x{21AA}\x{231A}-\x{231B}\x{2328}",
    r"\x{2388}\x{23CF}\x{23E9}-\x{23F3}\x{23F8}-\x{23FA}\x{24C2}\x{25AA}-\x{25AB}\x{25B6}\x{25C0}",
    r"\x{25FB}-\x{25FE}\x{2600}-\x{2605}\x{2607}-\x{2612}\x{2614}-\x{2685}\x{2690}-\x{2705}\x{2708}-\x{2712}",
    r"\x{2714}\x{2716}\x{271D}\x{2721}\x{2728}\x{2733}-\x{2734}\x{2744}\x{2747}\x{274C}\x{274E}",
    r"\x{2753}-\x{2755}\x{2757}\x{2763}-\x{2767}\x{2795}-\x{2797}\x{27A1}\x{27B0}\x{27BF}\x{2934}-\x{2935}",
    r"\x{2B05}-\x{2B07}\x{2B1B}-\x{2B1C}\x{2B50}\x{2B55}\x{3030}\x{303D}\x{3297}\x{3299}\x{1F000}-\x{1F0FF}",
    r"\x{1F10D}-\x{1F10F}\x{1F12F}\x{1F16C}-\x{1F171}\x{1F17E}-\x{1F17F}\x{1F18E}\x{1F191}-\x{1F19A}",
    r"\x{1F1AD}-\x{1F1E5}\x{1F201}-\x{1F20F}\x{1F21A}\x{1F22F}\x{1F232}-\x{1F23A}\x{1F23C}-\x{1F23F}",
    r"\x{1F249}-\x{1F3FA}\x{1F400}-\x{1F53D}\x{1F546}-\x{1F64F}\x{1F680}-\x{1F6FF}\x{1F774}-\x{1F77F}",
    r"\x{1F7D5}-\x{1F7FF}\x{1F80C}-\x{1F80F}\x{1F848}-\x{1F84F}\x{1F85A}-\x{1F85F}\x{1F888}-\x{1F88F}",
    r"\x{1F8AE}-\x{1F8FF}\x{1F90C}-\x{1F93A}\x{1F93C}-\x{1F945}\x{1F947}-\x{1FAFF}\x{1FC00}-\x{1FFFD}",
);

/// The scripts with no space between words, so each character is a token.
const CJK: &str = r"\p{Han}\p{Hiragana}\p{Katakana}";

/// The variation selectors of emoji and of ideographs. They are marks, but `™️` and `1️⃣` are the tokens of `™` and `1`.
const SELECTORS: &str = r"\x{FE00}-\x{FE0F}\x{E0100}-\x{E01EF}";

/// Letters, marks and digits: the characters of a word.
const WORD: &str = r"\p{L}\p{M}\p{N}";

/// The classes of RE2 in ClickHouse 26.8 are those of this version of Unicode: a letter that came later is no letter in
/// the index, so it is none in a query.
const KNOWN: &str = r"\p{Age=15.1}";

/// The characters of Unicode 18 that NFKC or lower case turns into older ones in this program (`icu_normalizer` and the
/// standard library), and that the ICU of ClickHouse 26.8, of Unicode 17, leaves as they are: they separate too.
const TOO_NEW: &str = concat!(
    r"[\x{558}\x{58B}\x{58C}\x{209D}-\x{209F}\x{A7DD}\x{A7E2}\x{AB6C}\x{AB6D}\x{107BB}-\x{107BF}",
    r"\x{1B123}-\x{1B126}\x{1D6A6}\x{1DF95}\x{1DFD0}-\x{1DFFF}]",
);

/// The normal form of the column `search_text`: valid UTF-8, NFKC, lower case, every final sigma a sigma.
pub const NORMAL_SQL: &str =
    "replaceAll(lowerUTF8(normalizeUTF8NFKC(toValidUTF8(search_text))), 'ς', 'σ')";

/// The tokens of the column `search_text`, with a space between them: the preprocessor of its index
/// (docs/spec/data.md#events). The tokenizer `splitByNonAlpha` splits it at the spaces, the only ASCII characters in it
/// that are neither letter nor digit.
pub static SQL: LazyLock<String> = LazyLock::new(|| {
    let alone = in_literal(&format!("([{CJK}{EMOJI}{SELECTORS}])"));
    let between = in_literal(&format!(r"[^{WORD}{EMOJI}]+\p{{M}}*"));
    format!(
        "replaceRegexpAll(replaceRegexpAll(concat(' ', {NORMAL_SQL}), '{alone}', ' \\\\1 '), '{between}', ' ')"
    )
});

/// A backslash of a pattern is two in a string literal of ClickHouse, which reads `\x` as a byte.
fn in_literal(pattern: &str) -> String {
    pattern.replace('\\', r"\\")
}

/// The patterns of [`tokens`], compiled once.
struct Patterns {
    too_new: Regex,
    /// A character that is a token of its own, or a selector. The spaces that go around it end the word before it and
    /// drop the marks after it, a selector among them.
    alone: Regex,
    /// What separates words, with the marks after it: a word starts with a letter or a digit.
    between: Regex,
    /// Characters with no space between words.
    run: Regex,
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    #[expect(
        clippy::expect_used,
        reason = "constant patterns, which every test of the analyzer compiles"
    )]
    let regex = |pattern: &str| Regex::new(pattern).expect("a valid pattern");
    Patterns {
        too_new: regex(TOO_NEW),
        alone: regex(&format!("[[[{CJK}]&&{KNOWN}]{EMOJI}{SELECTORS}]")),
        between: regex(&format!(
            r"[^[[{WORD}]&&{KNOWN}]{EMOJI}]+[\p{{M}}&&{KNOWN}]*"
        )),
        run: regex(&format!("[[{CJK}]&&{KNOWN}]+")),
    }
});

/// The normal form of `text`, as [`NORMAL_SQL`].
pub fn normal(text: &str) -> String {
    let known = PATTERNS.too_new.replace_all(text, " ");
    ComposingNormalizerBorrowed::new_nfkc()
        .normalize(&known)
        .to_lowercase()
        .replace('ς', "σ")
}

/// The runs of Han, Hiragana and Katakana characters in the normal form of `text`.
pub fn runs(text: &str) -> Vec<String> {
    let normal = normal(text);
    let runs = PATTERNS.run.find_iter(&normal);
    runs.map(|r| r.as_str().to_owned()).collect()
}

/// The tokens of `text`, in order, a repeated one each time.
pub fn tokens(text: &str) -> Vec<String> {
    let spaced = format!(" {}", normal(text));
    let spaced = PATTERNS.alone.replace_all(&spaced, " $0 ");
    PATTERNS
        .between
        .replace_all(&spaced, " ")
        .split(' ')
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}
