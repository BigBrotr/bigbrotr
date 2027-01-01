//! The one door of a text into a page. Markup is only what stands in this crate (`&'static str`); every other text goes
//! in escaped, so no page and no part can forget it.

use bigbrotr_core::is_hidden;

#[derive(Default)]
pub(crate) struct Markup(String);

impl Markup {
    pub(crate) fn raw(&mut self, markup: &'static str) -> &mut Markup {
        self.0.push_str(markup);
        self
    }

    /// A text between two tags. One that can change the direction of what stands beside it is closed in `<bdi>`.
    pub(crate) fn text(&mut self, text: &str) -> &mut Markup {
        if text.chars().any(turns) {
            self.raw("<bdi>").plain(text).raw("</bdi>")
        } else {
            self.plain(text)
        }
    }

    /// A text where no element can stand: the title of the document.
    pub(crate) fn plain(&mut self, text: &str) -> &mut Markup {
        for c in text.chars() {
            match c {
                '&' => self.0.push_str("&amp;"),
                '<' => self.0.push_str("&lt;"),
                '>' => self.0.push_str("&gt;"),
                '"' => self.0.push_str("&quot;"),
                '\'' => self.0.push_str("&#39;"),
                // A mark that opens or closes a direction: one without its pair would close the <bdi> around it and
                // turn our own words. The signed JSON shows it as an escape.
                '\r' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
                // HTML has no such character: it is shown by its picture, U+2400 and on
                c if c.is_control() && is_hidden(c) => {
                    let picture = char::from_u32(0x2400 + u32::from(c)).filter(|_| c < ' ');
                    self.0.push(picture.unwrap_or(char::REPLACEMENT_CHARACTER));
                }
                c => self.0.push(c),
            }
        }
        self
    }

    /// ` name="value"`
    pub(crate) fn attr(&mut self, name: &'static str, value: &str) -> &mut Markup {
        self.raw(" ").raw(name).raw("=\"").plain(value).raw("\"")
    }

    /// ` class="names"`, nothing for no name.
    pub(crate) fn class(&mut self, names: &str) -> &mut Markup {
        if names.is_empty() {
            self
        } else {
            self.attr("class", names)
        }
    }

    /// A number of a drawing, with at most three decimals.
    pub(crate) fn number(&mut self, n: f64) -> &mut Markup {
        let text = format!("{n:.3}");
        let text = text.trim_end_matches('0').trim_end_matches('.');
        self.plain(if text == "-0" { "0" } else { text })
    }

    pub(crate) fn into_string(self) -> String {
        self.0
    }
}

/// A letter of a script that runs from right to left, or a sign that turns the direction.
fn turns(c: char) -> bool {
    matches!(u32::from(c),
        0x0590..=0x08ff | 0x200e..=0x200f | 0xfb1d..=0xfdff | 0xfe70..=0xfeff
        | 0x10800..=0x10fff | 0x1e800..=0x1efff)
}
