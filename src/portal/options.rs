use anyhow::{Result, ensure};
use gtk::glib;
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    io::ErrorKind,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
};

pub type Filter = (String, Vec<(u32, String)>);
pub type Choice = (String, String, Vec<(String, String)>, String);

#[derive(Debug, PartialEq)]
pub enum Mode {
    Open,
    Folder,
    Save,
    SaveFiles(Vec<OsString>),
}

pub struct Options {
    pub mode: Mode,
    pub multiple: bool,
    pub modal: bool,
    pub accept: String,
    pub folder: PathBuf,
    pub name: String,
    pub filters: Vec<Filter>,
    pub selected: usize,
    pub choices: Vec<Choice>,
}

fn bytes(mut value: Vec<u8>) -> Result<OsString> {
    if value.last() == Some(&0) {
        value.pop();
    }
    ensure!(!value.contains(&0), "Embedded NUL");
    Ok(OsString::from_vec(value))
}

pub fn basename(value: &OsStr) -> bool {
    Path::new(value).file_name() == Some(value)
}

impl Options {
    pub fn parse(method: &str, dict: &glib::VariantDict) -> Result<Self> {
        let path = |key| -> Result<Option<PathBuf>> {
            Ok(dict
                .lookup::<Vec<u8>>(key)?
                .map(bytes)
                .transpose()?
                .map(PathBuf::from)
                .filter(|path| path.is_absolute()))
        };
        let (mode, default) = match method {
            "SaveFile" => (Mode::Save, "_Save"),
            "SaveFiles" => {
                let mut names = Vec::new();
                for value in dict.lookup::<Vec<Vec<u8>>>("files")?.unwrap_or_default() {
                    let name = bytes(value)?;
                    ensure!(basename(&name), "Only a single filename is allowed");
                    names.push(name);
                }
                ensure!(!names.is_empty(), "Missing filenames");
                (Mode::SaveFiles(names), "_Save")
            }
            _ if dict.lookup("directory")?.unwrap_or(false) => (Mode::Folder, "_Select"),
            _ => (Mode::Open, "_Open"),
        };
        let file = path("current_file")?;
        let folder = file
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_owned)
            .or(path("current_folder")?)
            .unwrap_or_else(glib::home_dir);
        let name = dict
            .lookup::<String>("current_name")?
            .filter(|s| basename(s.as_ref()))
            .or_else(|| file.as_deref()?.file_name()?.to_str().map(String::from))
            .unwrap_or_default();
        let mut filters = dict.lookup::<Vec<Filter>>("filters")?.unwrap_or_default();
        let mut selected = 0;
        if let Some(current) = dict.lookup::<Filter>("current_filter")? {
            if filters.is_empty() {
                filters.push(current);
            } else if let Some(index) = filters.iter().position(|f| f == &current) {
                selected = index;
            }
        }
        Ok(Self {
            mode,
            folder,
            name,
            filters,
            selected,
            multiple: method == "OpenFile" && dict.lookup("multiple")?.unwrap_or(false),
            modal: dict.lookup("modal")?.unwrap_or(true),
            accept: dict
                .lookup::<String>("accept_label")?
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default.into()),
            choices: dict.lookup::<Vec<Choice>>("choices")?.unwrap_or_default(),
        })
    }

    pub fn folders(&self) -> bool {
        matches!(self.mode, Mode::Folder | Mode::SaveFiles(_))
    }
}

// SaveFiles selects a destination only. Never create or truncate a file here.
// Account for existing entries (including dangling symlinks) and repetitions.
pub fn destinations(dir: &Path, names: &[OsString]) -> Result<Vec<PathBuf>> {
    let mut used = HashSet::new();
    let mut paths = Vec::with_capacity(names.len());
    for name in names {
        let file = Path::new(name);
        let mut path = dir.join(file);
        for n in 1.. {
            if !used.contains(&path) {
                match path.symlink_metadata() {
                    Err(e) if e.kind() == ErrorKind::NotFound => break,
                    Err(e) => return Err(e.into()),
                    Ok(_) => {}
                }
            }
            let mut candidate = file.file_stem().unwrap().to_os_string();
            candidate.push(format!(" ({n})"));
            if let Some(ext) = file.extension() {
                candidate.push(".");
                candidate.push(ext);
            }
            path = dir.join(candidate);
        }
        used.insert(path.clone());
        paths.push(path);
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restrict_names_to_destination() {
        for name in ["", "/", "/tmp/x", "../x", "..", ".", "foo/", "foo/bar"] {
            assert!(!basename(name.as_ref()));
        }
        assert!(bytes(b"good\0hidden".to_vec()).is_err());
        assert_eq!(bytes(b"a\xff\0".to_vec()).unwrap().into_vec(), b"a\xff");
    }

    #[test]
    fn save_files_never_overwrites_or_creates() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        std::os::unix::fs::symlink("missing", dir.join("x.md")).unwrap();
        std::fs::write(dir.join("x (1).md"), "kept").unwrap();
        let paths = destinations(dir, &["x.md".into(), "x.md".into()]).unwrap();
        assert_eq!(paths, [dir.join("x (2).md"), dir.join("x (3).md")]);
        assert!(!paths.iter().any(|p| p.exists()));
    }
}
