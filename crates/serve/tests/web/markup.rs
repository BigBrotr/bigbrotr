//! A reader of HTML and SVG text for the tests: the tags with their attributes, and the text between them, as the
//! tokenizer of a browser finds them. It knows no template and no block of the product.

/// One tag, and the text up to the next one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tag {
    /// `div`, `/div`, `!doctype`.
    pub(crate) name: String,
    pub(crate) attributes: Vec<(String, String)>,
    /// Without its character references.
    pub(crate) text: String,
}

impl Tag {
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        let mut found = self.attributes.iter().filter(|(n, _)| n == name);
        let value = found.next().map(|(_, v)| v.as_str());
        assert!(found.next().is_none(), "{name} twice in {self:?}");
        value
    }

    pub(crate) fn is(&self, class: &str) -> bool {
        self.get("class")
            .is_some_and(|c| c.split(' ').any(|c| c == class))
    }
}

/// The tags of `text`, in their order.
pub(crate) fn tags(text: &str) -> Vec<Tag> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        let after = &rest[at + 1..];
        let starts = after.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!');
        if !starts {
            rest = after;
            continue;
        }
        let end = after.find(|c: char| c.is_whitespace() || c == '>').unwrap();
        let name = after[..end].trim_end_matches('/').to_ascii_lowercase();
        let (attributes, tail) = attributes(&after[end..]);
        let next = tail.find('<').unwrap_or(tail.len());
        out.push(Tag {
            name,
            attributes,
            text: decoded(&tail[..next]),
        });
        rest = tail;
    }
    out
}

/// The attributes of a tag, and what follows its `>`.
fn attributes(mut rest: &str) -> (Vec<(String, String)>, &str) {
    let mut out = Vec::new();
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        if let Some(tail) = rest.strip_prefix('>') {
            return (out, tail);
        }
        assert!(!rest.is_empty(), "a tag without its end");
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '=' | '>' | '/'))
            .unwrap();
        let name = rest[..end].to_ascii_lowercase();
        rest = &rest[end..];
        let value = match rest.strip_prefix('=') {
            None => "",
            Some(quoted) => {
                let quote = quoted.chars().next().unwrap();
                assert!(matches!(quote, '"' | '\''), "an unquoted value of {name}");
                let end = quoted[1..].find(quote).unwrap() + 1;
                rest = &quoted[end + 1..];
                &quoted[1..end]
            }
        };
        out.push((name, decoded(value)));
    }
}

fn decoded(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let end = at
            + rest[at..]
                .find(';')
                .unwrap_or_else(|| panic!("a bare & in {text:.80}"));
        let name = &rest[at + 1..end];
        let number = name.strip_prefix('#').map(|n| match n.strip_prefix('x') {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => n.parse(),
        });
        out.push(match (name, number) {
            (_, Some(n)) => char::from_u32(n.unwrap()).unwrap(),
            ("lt", _) => '<',
            ("gt", _) => '>',
            ("amp", _) => '&',
            ("quot", _) => '"',
            ("nbsp", _) => '\u{a0}',
            other => panic!("an unknown reference {other:?}"),
        });
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// `tags` from the element with `id` to its end.
pub(crate) fn within<'a>(tags: &'a [Tag], id: &str) -> &'a [Tag] {
    let from = tags.iter().position(|t| t.get("id") == Some(id)).unwrap();
    let name = &tags[from].name;
    let mut depth = 0;
    let end = tags[from..].iter().position(|t| {
        depth += i32::from(&t.name == name);
        depth -= i32::from(t.name.strip_prefix('/') == Some(name));
        depth == 0
    });
    &tags[from..from + end.unwrap()]
}

pub(crate) fn said(tags: &[Tag]) -> String {
    tags.iter().map(|t| t.text.as_str()).collect()
}

/// A `<summary>` with a tag in it that HTML does not allow there: text, and one heading.
pub(crate) fn not_of_a_summary(tags: &[Tag]) -> Option<&Tag> {
    const PHRASING: [&str; 9] = [
        "span", "b", "svg", "use", "code", "var", "wbr", "small", "abbr",
    ];
    let mut is_in = false;
    tags.iter().find(|tag| {
        let name = tag.name.trim_start_matches('/');
        match tag.name.as_str() {
            "summary" => is_in = true,
            "/summary" => is_in = false,
            _ if is_in => return !(PHRASING.contains(&name) || ["h2", "h3"].contains(&name)),
            _ => {}
        }
        false
    })
}

/// The kinds that a page names in sight, "kind 7 reaction", with no link to the page of the kind. A chart, a choice, the
/// title of the page and its answer name what they are of, and the closed parts and the forms are no place for a link.
pub(crate) fn kinds_without_a_link(tags: &[Tag]) -> Vec<String> {
    const ASIDE: [&str; 8] = ["head", "svg", "nav", "h1", "details", "form", "code", "pre"];
    let mut depth = 0;
    let (mut href, mut is_answer) = (None, false);
    // each character with the link that it is a part of
    let mut seen: Vec<(char, Option<&str>)> = Vec::new();
    for tag in tags {
        match tag.name.as_str() {
            "a" => href = tag.get("href"),
            "/a" => href = None,
            "p" => is_answer = tag.is("ans") || tag.is("also") || tag.is("chart-y"),
            "/p" => is_answer = false,
            name if ASIDE.contains(&name) => depth += 1,
            name if name
                .strip_prefix('/')
                .is_some_and(|name| ASIDE.contains(&name)) =>
            {
                depth -= 1
            }
            _ => {}
        }
        // the end of a cell or of a line is the end of a number
        if !["a", "/a", "span", "/span", "b", "/b", "code", "/code"].contains(&&*tag.name) {
            seen.push((' ', None));
        }
        if depth == 0 && !is_answer {
            seen.extend(tag.text.replace('\u{a0}', " ").chars().map(|c| (c, href)));
        }
    }
    let text: Vec<char> = seen.iter().map(|(c, _)| *c).collect();
    let mut alone = Vec::new();
    for at in 0..text.len() {
        let word = ["kind ", "kinds "].into_iter().find(|word| {
            let is_start = at == 0 || !text[at - 1].is_alphanumeric();
            is_start && text[at..].iter().take(word.len()).copied().eq(word.chars())
        });
        let Some(word) = word else { continue };
        let mut from = at + word.len();
        // a list of kinds: `1, 7`
        loop {
            let number: String = text[from..]
                .iter()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if number.is_empty() {
                break;
            }
            if seen[from].1 != Some(&*format!("/kinds/{number}")) {
                alone.push(format!("{word}{number}"));
            }
            from += number.len();
            if !text[from..].starts_with(&[',', ' ']) {
                break;
            }
            from += 2;
        }
    }
    alone
}
