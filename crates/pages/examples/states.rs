//! Writes each place in each of its states into a folder, to look at: `cargo run --example states -- FOLDER`.

// The states are test code: an unwrap there stops the example.
#![allow(clippy::unwrap_used)]

#[path = "../tests/states/mod.rs"]
mod states;

use std::error::Error;
use std::fs;
use std::path::PathBuf;

use bigbrotr_pages::text::Screen;
use bigbrotr_pages::{html, style, text};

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
    for place in states::every_place() {
        let file = |end: &str| folder.join(format!("{}.{end}", place.name));
        let print = |only| text::page(&place.page, &screen, only).ok_or("no screen");
        let sections = place.page.rows.iter().flatten();
        let asked: Vec<&str> = sections.filter(|one| one.asked).map(|one| one.id).collect();
        let mut screens = print(None)?;
        for id in asked {
            screens.push_str(&format!("\n$ --{id}\n{}", print(Some(id))?));
        }
        fs::write(file("html"), html::page(&place.page, "style"))?;
        fs::write(file("txt"), screens)?;
        fs::write(file("json"), serde_json::to_string_pretty(&place.json)?)?;
    }
    Ok(())
}
