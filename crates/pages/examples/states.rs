//! Writes the event in each of its states into a folder, to look at: `cargo run --example states -- FOLDER`.

// The states are test code: an unwrap there stops the example.
#![allow(clippy::unwrap_used)]

#[path = "../tests/states/mod.rs"]
mod states;

use std::error::Error;
use std::fs;
use std::path::PathBuf;

use bigbrotr_pages::text::Screen;
use bigbrotr_pages::{event, html, style, text};

fn main() -> Result<(), Box<dyn Error>> {
    let folder = PathBuf::from(std::env::args().nth(1).ok_or("give a folder")?);
    for (name, _, bytes) in style::FILES {
        let file = folder.join("style").join(name);
        fs::create_dir_all(file.parent().ok_or("no folder")?)?;
        fs::write(file, bytes)?;
    }
    let screen = Screen {
        width: 80,
        color: false,
        ascii: false,
        all: false,
    };
    for (name, event) in states::all() {
        let page = event::page(&event);
        fs::write(
            folder.join(format!("{name}.html")),
            html::page(&page, "style"),
        )?;
        fs::write(
            folder.join(format!("{name}.txt")),
            text::page(&page, &screen, None).ok_or("no screen")?,
        )?;
        fs::write(
            folder.join(format!("{name}.json")),
            serde_json::to_string_pretty(&event)?,
        )?;
    }
    Ok(())
}
