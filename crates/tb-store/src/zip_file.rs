//! Writing zip files.

use std::{
    ffi::OsString,
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
};

use zip::{ZipWriter, write::SimpleFileOptions};

use crate::Result;

pub struct Zip(ZipWriter<BufWriter<File>>);

impl Zip {
    pub fn add(&mut self, name: &str, content: &[u8]) -> Result<()> {
        self.0.start_file(name, SimpleFileOptions::default())?;
        self.0.write_all(content)?;
        Ok(())
    }

    pub fn add_json(&mut self, name: &str, value: &impl serde::Serialize) -> Result<()> {
        self.add(name, &serde_json::to_vec_pretty(value)?)
    }
}

/// Writes next to `file` first, so that a failure cannot leave half a file or spoil an old one.
pub fn write(file: &Path, fill: impl FnOnce(&mut Zip) -> Result<()>) -> Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut partial = OsString::from(file);
    partial.push(".partial");
    let written = (|| {
        let mut zip = Zip(ZipWriter::new(BufWriter::new(File::create(&partial)?)));
        fill(&mut zip)?;
        let file_written = zip.0.finish()?.into_inner()?;
        file_written.sync_all()?;
        drop(file_written);
        fs::rename(&partial, file)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written
}

/// Usable as a file name on every system, whatever is in `text`.
pub fn safe_name(text: &str) -> String {
    text.chars()
        .take(80)
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' => c,
            _ => '_',
        })
        .collect()
}
