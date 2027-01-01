//! The files that every page loads: the one style of the product, its fonts and its mark.

/// Name, media type, bytes.
pub const FILES: [(&str, &str, &[u8]); 7] = [
    (
        "bigbrotr.css",
        "text/css; charset=utf-8",
        include_bytes!("../style/bigbrotr.css"),
    ),
    (
        "fonts/AtkinsonHyperlegibleNext.woff2",
        "font/woff2",
        include_bytes!("../style/fonts/AtkinsonHyperlegibleNext.woff2"),
    ),
    (
        "fonts/AtkinsonHyperlegibleNext-Italic.woff2",
        "font/woff2",
        include_bytes!("../style/fonts/AtkinsonHyperlegibleNext-Italic.woff2"),
    ),
    (
        "fonts/IosevkaFixed-Regular.woff2",
        "font/woff2",
        include_bytes!("../style/fonts/IosevkaFixed-Regular.woff2"),
    ),
    (
        "fonts/IosevkaFixed-SemiBold.woff2",
        "font/woff2",
        include_bytes!("../style/fonts/IosevkaFixed-SemiBold.woff2"),
    ),
    (
        "mark/mark.svg",
        "image/svg+xml",
        include_bytes!("../style/mark/mark.svg"),
    ),
    (
        "mark/favicon.svg",
        "image/svg+xml",
        include_bytes!("../style/mark/favicon.svg"),
    ),
];
