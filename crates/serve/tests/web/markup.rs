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
    let mut out: Vec<Tag> = Vec::new();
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
        rest = tail;
        // a place where a line may break: the text goes on, as in the text content of a browser
        if let Some(open) = out.last_mut().filter(|_| name == "wbr") {
            open.text.push_str(&decoded(&tail[..next]));
            continue;
        }
        out.push(Tag {
            name,
            attributes,
            text: decoded(&tail[..next]),
        });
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

/// The words of `tags` with one space where the page has any.
pub(crate) fn words(tags: &[Tag]) -> String {
    said(tags).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn links(page: &[Tag]) -> Vec<&str> {
    page.iter().filter_map(|tag| tag.get("href")).collect()
}

/// The cells of the rows of the tables in the element `id`.
pub(crate) fn rows(page: &[Tag], id: &str) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut is_cell = false;
    for tag in within(page, id) {
        match tag.name.as_str() {
            "tr" => {
                rows.push(Vec::new());
                is_cell = false;
            }
            // a drawing repeats a number of its row
            "td" if tag.is("barc") => is_cell = false,
            "td" => {
                rows.last_mut().unwrap().push(tag.text.clone());
                is_cell = true;
            }
            "/table" => is_cell = false,
            _ if is_cell => {
                let cell = rows.last_mut().and_then(|row| row.last_mut());
                cell.unwrap().push_str(&tag.text);
            }
            _ => {}
        }
    }
    rows.retain(|row| !row.is_empty());
    for cell in rows.iter_mut().flatten() {
        *cell = cell.replace('\u{a0}', " ").trim().to_owned();
    }
    rows
}
