//! Project tools are opt-in. Nothing runs in a folder merely because the user
//! opened it, and all Git reads stay outside the GTK thread.
use super::{tools::*, *};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsStr,
    fs,
    io::Read,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

struct Change {
    path: PathBuf,
    status: &'static str,
}

struct Repo {
    root: PathBuf,
    branch: String,
    changes: Vec<Change>,
}

fn git(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut child = Command::new("timeout")
        .args([
            "-k",
            "1",
            "8",
            "git",
            "--no-pager",
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-C",
        ])
        .arg(path)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        // System-wide Git LFS is common on A5OS. Keep external filters and
        // inherited command overrides out of this read-only status view.
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .context("Could not start Git")?;
    let mut data = Vec::new();
    let result = child
        .stdout
        .take()
        .unwrap()
        .take(2_000_001)
        .read_to_end(&mut data);
    let status = child.wait()?;
    result?;
    ensure!(
        data.len() <= 2_000_000,
        "The list of changes is too large to display."
    );
    ensure!(status.success(), "Git could not read this working tree.");
    Ok(data)
}

fn parse_status(root: PathBuf, data: &[u8]) -> Result<Repo> {
    let mut lines = data.split(|b| *b == 0);
    let header = lines
        .next()
        .and_then(|line| line.strip_prefix(b"## "))
        .context("No Git branch information")?;
    let branch = String::from_utf8_lossy(header).into_owned();
    let changes = lines
        .filter_map(|line| {
            if line.len() <= 3 || line[2] != b' ' {
                return None;
            }
            let path = Path::new(OsStr::from_bytes(&line[3..]));
            if !path
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                return None;
            }
            let status = match &line[..2] {
                b"??" => "Untracked",
                b"AA" | b"DD" | b"UU" | b"AU" | b"UA" | b"DU" | b"UD" => "Conflict",
                [b'D', _] | [_, b'D'] => "Deleted",
                [b'A', b' '] => "Added",
                [b' ', _] => "Modified",
                [_, b' '] => "Staged",
                _ => "Staged and modified",
            };
            Some(Change {
                path: path.to_owned(),
                status,
            })
        })
        .collect();
    Ok(Repo {
        root,
        branch,
        changes,
    })
}

fn project(path: &Path) -> Result<Option<Repo>> {
    if !path.ancestors().any(|dir| dir.join(".git").exists()) {
        return Ok(None);
    }
    let result = git(path, &["rev-parse", "--show-toplevel"])?;
    let root = Path::new(OsStr::from_bytes(
        result.strip_suffix(b"\n").unwrap_or(&result),
    ));
    ensure!(root.is_absolute(), "Cannot determine the project location.");
    // Even read-only status can invoke a configured clean or long-running
    // filter. Check the effective config, including worktrees and includes,
    // before asking Git to inspect the index. Never evaluate filter commands.
    let keys = git(
        root,
        &["config", "--includes", "--null", "--name-only", "--list"],
    )?;
    ensure!(
        !keys
            .split(|b| *b == 0)
            .any(|key| key.starts_with(b"filter.")
                && (key.ends_with(b".clean") || key.ends_with(b".process"))),
        "Git status is unavailable because this project uses external file filters."
    );
    let status = git(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--branch",
            "--no-renames",
            "--ignore-submodules=all",
        ],
    )?;
    Ok(Some(parse_status(root.to_owned(), &status)?))
}

impl Browser {
    pub(super) fn program(&self, command: &str, paths: &[PathBuf], working_dir: Option<&Path>) {
        let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
        if let Some(dir) = working_dir {
            launcher.set_cwd(dir);
        }
        let args = std::iter::once(OsStr::new(command))
            .chain(paths.iter().map(|p| p.as_os_str()))
            .collect::<Vec<_>>();
        match launcher.spawn(&args) {
            Ok(proc) => {
                let parent = self.parent().downgrade();
                glib::spawn_future_local(async move {
                    if proc.wait_check_future().await.is_err()
                        && let Some(parent) = parent.upgrade()
                    {
                        gtk::AlertDialog::builder()
                            .message("The application could not complete this request.")
                            .build()
                            .show(Some(&parent));
                    }
                });
            }
            Err(e) => self.notify(e.message()),
        }
    }

    pub(super) fn project(self: &Rc<Self>, dir: gio::File) {
        let Some(path) = local_path(&dir) else {
            self.notify("Choose a local project folder.");
            return;
        };
        let panel = Panel::new("Project", &name(&dir));
        let actions = panel.group("Open this folder");
        let terminal = row(
            &actions,
            "utilities-terminal-symbolic",
            "Open in Terminal",
            &dir.parse_name(),
        );
        let local = path.clone();
        activate(&terminal, &panel.dialog, self, move |b| {
            b.program("x-terminal-emulator", &[], Some(&local))
        });
        let save = row(
            &actions,
            "window-new-symbolic",
            "Save Workspace",
            "Return to this set of tabs and panes",
        );
        activate(&save, &panel.dialog, self, |b| b.save_workspace(false));
        let spin = loading(&panel.body, "Reading project files…");
        panel.present(self);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok((repo, readme)) = gio::spawn_blocking(move || {
                let repo = project(&path);
                let root = repo
                    .as_ref()
                    .ok()
                    .and_then(|r| r.as_ref())
                    .map_or(path.as_path(), |r| r.root.as_path());
                let readme = ["README.md", "README.txt", "README", "README.rst"]
                    .iter()
                    .map(|s| root.join(s))
                    .find(|f| f.symlink_metadata().is_ok_and(|m| m.is_file()));
                (repo, readme)
            })
            .await
            else {
                return;
            };
            let Some(b) = weak.upgrade() else { return };
            panel.body.remove(&spin);
            if let Some(path) = readme
                && glib::find_program_in_path("a5os-editor").is_some()
            {
                let edit = row(
                    &actions,
                    "org.a5os.Editor",
                    "Edit README",
                    &path.to_string_lossy(),
                );
                activate(&edit, &panel.dialog, &b, move |b| {
                    b.program("a5os-editor", std::slice::from_ref(&path), None)
                });
            }
            let repo = match repo {
                Ok(Some(repo)) => repo,
                Ok(None) => {
                    note(&panel.body, "This folder is outside a Git working tree.");
                    return;
                }
                Err(e) => {
                    note(&panel.body, &e.to_string());
                    return;
                }
            };
            let list = panel.group("Git");
            let r = row(
                &list,
                "folder-projects-symbolic",
                &repo.branch,
                &repo.root.to_string_lossy(),
            );
            let root = gio::File::for_path(&repo.root);
            activate(&r, &panel.dialog, &b, move |b| b.add_tab(root.clone()));
            if repo.changes.is_empty() {
                row(
                    &list,
                    "object-select-symbolic",
                    "Working tree clean",
                    "No local changes",
                );
                return;
            }
            let n = repo.changes.len();
            let list = panel.group(&format!("Changes · {n}"));
            for change in repo.changes.into_iter().take(150) {
                let icon = match change.status {
                    "Deleted" => "edit-delete-symbolic",
                    "Added" | "Untracked" => "list-add-symbolic",
                    "Conflict" => "dialog-warning-symbolic",
                    _ => "document-edit-symbolic",
                };
                let r = row(&list, icon, &change.path.to_string_lossy(), change.status);
                if change.status != "Deleted" {
                    let file = gio::File::for_path(repo.root.join(&change.path));
                    activate(&r, &panel.dialog, &b, move |b| b.reveal_item(&file));
                }
            }
            if n > 150 {
                note(&panel.body, "Showing the first 150 changes.");
            }
        });
    }
}

type Version = (String, PathBuf, u64, i64);

fn versions(file: &Path) -> (Vec<Version>, bool) {
    use std::os::unix::fs::MetadataExt;
    let mut truncated = false;
    let mut result = Vec::new();
    let mut add = |title: String, path: PathBuf| {
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.is_file()
        {
            result.push((title, path, meta.len(), meta.mtime()));
        }
    };
    let mut backup = file.as_os_str().to_os_string();
    backup.push("~");
    add("Editor backup".into(), PathBuf::from(backup));
    for root in file.ancestors().skip(1) {
        let Ok(relative) = file.strip_prefix(root) else {
            continue;
        };
        for (dir, inside) in [(".snapshots", "snapshot"), (".zfs/snapshot", "")] {
            let base = root.join(dir);
            if !base.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                continue;
            }
            let Ok(entries) = fs::read_dir(&base) else {
                continue;
            };
            let mut candidates = entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .take(16_385)
                .collect::<Vec<_>>();
            // Directory order is arbitrary. Pick the latest Snapper IDs or
            // named snapshot directories *before* limiting filesystem reads.
            candidates.sort_by_cached_key(|e| {
                std::cmp::Reverse((
                    e.file_name().to_string_lossy().parse::<u64>().ok(),
                    e.metadata().ok().map(|m| m.mtime()),
                ))
            });
            truncated |= candidates.len() > 512;
            for entry in candidates.into_iter().take(512) {
                let name = entry.file_name().to_string_lossy().into_owned();
                let snapshot = entry.path().join(inside);
                let path = snapshot.join(relative);
                // Only expose entries inside the snapshot itself. In particular,
                // never follow a link to a different file during a restore.
                if let (Ok(real), Ok(expected)) = (path.canonicalize(), root.canonicalize())
                    && real
                        == expected
                            .join(dir)
                            .join(entry.file_name())
                            .join(inside)
                            .join(relative)
                {
                    add(format!("Snapshot {name}"), path);
                }
            }
        }
    }
    truncated |= result.len() > 100;
    result.truncate(100);
    (result, truncated)
}

impl Browser {
    pub(super) fn versions(self: &Rc<Self>, files: &[gio::File]) {
        let [file] = files else {
            self.notify("Select one local file.");
            return;
        };
        let Some(path) = local_path(file) else {
            self.notify("Select a local file.");
            return;
        };
        let panel = Panel::new("Previous Versions", &name(file));
        let spin = loading(&panel.body, "Looking for snapshots…");
        panel.present(self);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let (items, truncated) = gio::spawn_blocking(move || versions(&path))
                .await
                .unwrap_or_default();
            let Some(b) = weak.upgrade() else { return };
            panel.body.remove(&spin);
            if truncated {
                note(
                    &panel.body,
                    "Showing up to 100 versions. Only the most recent 512 snapshots per location are checked.",
                );
            }
            if items.is_empty() {
                panel.body.append(
                    &adw::StatusPage::builder()
                        .icon_name("document-revert-symbolic")
                        .title("No Previous Versions")
                        .description(
                            "Files checks readable Snapper and ZFS snapshots and editor backups.",
                        )
                        .build(),
                );
                return;
            }
            let list = panel.group("Copy a version to a folder");
            for (title, path, size, modified) in items {
                let date = glib::DateTime::from_unix_local(modified)
                    .and_then(|d| d.format("%x %H:%M"))
                    .unwrap_or_default();
                let r = row(
                    &list,
                    "document-revert-symbolic",
                    &title,
                    &format!("{date} · {} · {}", glib::format_size(size), path.display()),
                );
                activate(&r, &panel.dialog, &b, move |b| {
                    let ops = b.ops.get().unwrap().clone();
                    let file = gio::File::for_path(&path);
                    crate::extras::destination(b.parent(), "copy", move |dest| {
                        ops.transfer(vec![file.clone()], dest, false)
                    });
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projects_with_external_file_filters_are_not_inspected() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        git(root, &["init", "-q"])?;
        assert!(project(root)?.is_some());
        let included = root.join(".git/filters");
        git(root, &["config", "include.path", "filters"])?;
        for option in ["clean", "process"] {
            fs::write(
                &included,
                format!("[filter \"example\"]\n{option} = false\n"),
            )?;
            let error = project(root).err().context("Expected filter rejection")?;
            assert!(error.to_string().contains("external file filters"));
        }
        Ok(())
    }
    #[test]
    fn nul_delimited_git_rows_do_not_split_or_escape_paths() {
        let repo = parse_status(
            "/tmp".into(),
            b"## topic\0 M two words\0A  a\nb\0?? ../escape\0UU merge\0",
        )
        .unwrap();
        assert_eq!(repo.branch, "topic");
        assert_eq!(repo.changes.len(), 3);
        assert_eq!(repo.changes[1].path, Path::new("a\nb"));
        assert_eq!(repo.changes[2].status, "Conflict");
    }
    #[test]
    fn latest_snapper_numbers_come_first() -> Result<()> {
        let root = tempfile::tempdir()?;
        for id in [5, 99, 100, 199, 250] {
            let base = root.path().join(format!(".snapshots/{id}/snapshot"));
            fs::create_dir_all(&base)?;
            fs::write(base.join("file"), "copy")?;
        }
        let (items, truncated) = versions(&root.path().join("file"));
        assert!(!truncated);
        assert_eq!(items[0].0, "Snapshot 250");
        assert_eq!(items[1].0, "Snapshot 199");
        Ok(())
    }
    #[test]
    fn only_list_real_files_inside_snapshots() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join(".snapshots/5/snapshot/folder");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("file"), "old").unwrap();
        let local = root.path().join("folder/file");
        assert_eq!(versions(&local).0[0].2, 3);
        std::os::unix::fs::symlink(base.join("file"), base.join("link")).unwrap();
        assert!(versions(&local.with_file_name("link")).0.is_empty());
    }
}
