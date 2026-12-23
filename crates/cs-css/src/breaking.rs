//! Where lines may end (CSS Text 3 §5): `word-break`, `line-break`,
//! `overflow-wrap` and `hyphens`. All are inherited.

/// `word-break`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WordBreak {
    #[default]
    Normal,
    BreakAll,
    KeepAll,
    /// Like `Normal` with `overflow-wrap: anywhere`.
    BreakWord,
}

/// `line-break`; `auto` is `Normal`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineBreak {
    Loose,
    #[default]
    Normal,
    Strict,
    Anywhere,
}

/// `overflow-wrap`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OverflowWrap {
    #[default]
    Normal,
    BreakWord,
    Anywhere,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Breaking {
    pub words: WordBreak,
    pub lines: LineBreak,
    pub overflow: OverflowWrap,
    /// `hyphens: none`: not even at a soft hyphen. (`auto` is `manual`:
    /// there are no dictionaries.)
    pub no_hyphens: bool,
}

impl Breaking {
    /// May a word that does not fit on a line break anywhere?
    pub fn breaks_words(&self) -> bool {
        self.overflow != OverflowWrap::Normal || self.words == WordBreak::BreakWord
    }

    /// Do those breaks make the min-content width smaller?
    pub fn shrinks(&self) -> bool {
        self.overflow == OverflowWrap::Anywhere || self.words == WordBreak::BreakWord
    }

    /// Take one property's value from `src`; false: none of ours.
    pub(crate) fn copy(&mut self, property: &str, src: &Breaking) -> bool {
        match property {
            "word-break" => self.words = src.words,
            "line-break" => self.lines = src.lines,
            "overflow-wrap" | "word-wrap" => self.overflow = src.overflow,
            "hyphens" | "-webkit-hyphens" => self.no_hyphens = src.no_hyphens,
            _ => return false,
        }
        true
    }

    /// Parse a declaration's keyword; false: it is invalid.
    pub(crate) fn apply(&mut self, property: &str, value: Option<&str>) -> bool {
        match (property, value) {
            ("word-break", Some("normal")) => self.words = WordBreak::Normal,
            ("word-break", Some("break-all")) => self.words = WordBreak::BreakAll,
            ("word-break", Some("keep-all")) => self.words = WordBreak::KeepAll,
            ("word-break", Some("break-word")) => self.words = WordBreak::BreakWord,
            ("line-break", Some("auto" | "normal")) => self.lines = LineBreak::Normal,
            ("line-break", Some("loose")) => self.lines = LineBreak::Loose,
            ("line-break", Some("strict")) => self.lines = LineBreak::Strict,
            ("line-break", Some("anywhere")) => self.lines = LineBreak::Anywhere,
            ("overflow-wrap" | "word-wrap", Some("normal")) => self.overflow = OverflowWrap::Normal,
            ("overflow-wrap" | "word-wrap", Some("break-word")) => {
                self.overflow = OverflowWrap::BreakWord
            }
            ("overflow-wrap" | "word-wrap", Some("anywhere")) => {
                self.overflow = OverflowWrap::Anywhere
            }
            ("hyphens" | "-webkit-hyphens", Some("manual" | "auto")) => self.no_hyphens = false,
            ("hyphens" | "-webkit-hyphens", Some("none")) => self.no_hyphens = true,
            _ => return false,
        }
        true
    }
}
