//! Optional, read-only LocalSearch integration. A missing index or CLI should
//! never prevent the file view's ordinary traversal from returning matches.
use gtk::{gio, glib, prelude::*};
use std::{collections::HashSet, ffi::OsStr, time::Duration};

const QUERY: &str = r#"
SELECT DISTINCT ?url WHERE {
  { ?file a nfo:FileDataObject ; nfo:fileName ?name ; nie:url ?url .
    FILTER (CONTAINS(LCASE(?name), LCASE(~name))) }
  UNION
  { ?doc fts:match ~text ; nie:isStoredAs ?file . ?file nie:url ?url }
  FILTER (STRSTARTS(?url, ~folder))
} LIMIT 500
"#;

// LocalSearch interprets its own matching syntax after SPARQL binding.
// Preserve words, suppress operators and match an incomplete final word.
fn terms(query: &str) -> Option<String> {
    let words = query
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ");
    (!words.is_empty()).then(|| format!("{words}*"))
}

fn parse_results(dir: &gio::File, output: &str, hidden: bool) -> Vec<gio::File> {
    let Some(base) = dir.path() else {
        return vec![];
    };
    let mut seen = HashSet::new();
    output
        .lines()
        .filter_map(|line| {
            let uri = line.trim();
            if !uri.starts_with("file:///") {
                return None;
            }
            let file = gio::File::for_uri(uri);
            let path = file.path()?;
            let relative = path.strip_prefix(&base).ok()?;
            if relative.as_os_str().is_empty()
                || (!hidden
                    && relative.iter().any(|part| {
                        let bytes = part.as_encoded_bytes();
                        bytes.starts_with(b".") || bytes.ends_with(b"~")
                    }))
            {
                return None;
            }
            seen.insert(path).then_some(file)
        })
        .take(500)
        .collect()
}

pub async fn search(dir: &gio::File, query: &str, hidden: bool) -> Vec<gio::File> {
    let query = query.trim();
    if !dir.is_native() || query.len() > 4096 || query.contains('\0') {
        return vec![];
    }
    let Some(text) = terms(query) else {
        return vec![];
    };
    let mut folder = format!("folder:s:{}", dir.uri());
    if !folder.ends_with('/') {
        folder.push('/');
    }
    let name = format!("name:s:{query}");
    let text = format!("text:s:{text}");
    let args = [
        "tinysparql",
        "query",
        "--dbus-service",
        "org.freedesktop.LocalSearch3",
        "--query",
        QUERY,
        "--arg",
        &folder,
        "--arg",
        &name,
        "--arg",
        &text,
    ];
    let argv = args.map(OsStr::new);
    let launcher = gio::SubprocessLauncher::new(
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
    );
    launcher.setenv("LC_ALL", "C.UTF-8", true);
    let Ok(process) = launcher.spawn(&argv) else {
        return vec![];
    };
    // Dropping a GIO communication future cancels the pipes but leaves the
    // process running. Shell queries can be superseded on every keystroke.
    struct Running<'a>(&'a gio::Subprocess);
    impl Drop for Running<'_> {
        fn drop(&mut self) {
            if self.0.identifier().is_some() {
                self.0.force_exit();
            }
        }
    }
    let _running = Running(&process);
    let result =
        glib::future_with_timeout(Duration::from_secs(5), process.communicate_future(None)).await;
    match result {
        Ok(Ok((Some(data), _))) if process.is_successful() => {
            parse_results(dir, &String::from_utf8_lossy(&data), hidden)
        }
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_local_descendants_once() {
        let dir = gio::File::for_path("/fixture/.base");
        let text = "Results:\n  file:///fixture/.base/rep%20ort.txt\n file:///fixture/.base/rep%20ort.txt\n file:///fixture/.base\n file:///fixture/.base/../other\n file:///fixture/.baseball/other\n smb://server/path\n file:///fixture/.base/.private/file\n file:///fixture/.base/old~\n";
        let files = parse_results(&dir, text, false);
        assert_eq!(files.len(), 1);
        assert_eq!(
            files[0].path().unwrap().to_str(),
            Some("/fixture/.base/rep ort.txt")
        );
        assert_eq!(parse_results(&dir, text, true).len(), 3);
    }
    #[test]
    fn fts_is_plain_text() {
        assert_eq!(
            terms("Stål AND 'draft*.pdf'").as_deref(),
            Some("stål and draft pdf*")
        );
        assert_eq!(terms("()!*"), None);
    }
}
