//! The avatar of an author, drawn from the key (docs/spec/security.md#output): no image is ever fetched.

use askama::Template;
use bigbrotr_core::PubKey;

use super::html::Html;

#[derive(Template)]
#[template(
    source = r#"<svg class="avatar" viewBox="0 0 5 5" width="{{ px }}" height="{{ px }}" aria-hidden="true">{% for (x, y) in cells %}<rect x="{{ x }}" y="{{ y }}" width="1" height="1"/>{% endfor %}</svg>"#,
    ext = "html"
)]
struct Avatar {
    px: u8,
    cells: Vec<(u8, u8)>,
}

/// Five by five cells of `px` pixels, the right half the mirror of the left, from the first 15 bits of the BLAKE3 of
/// the key: a hash, because an author can choose the first bytes of a key.
pub fn avatar(key: &PubKey, px: u8) -> Html {
    let hash = blake3::hash(&key.0);
    let bits = u16::from_be_bytes([hash.as_bytes()[0], hash.as_bytes()[1]]);
    let cells = (0..5)
        .flat_map(|y| (0..5).map(move |x: u8| (x, y)))
        .filter(|(x, y)| bits >> (y * 3 + x.min(&(4 - x))) & 1 == 1)
        .collect();
    Html::of(&Avatar { px, cells })
}
