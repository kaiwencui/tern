//! Opening the links and local file paths the user Command-clicks. What a
//! program prints decides what can be clicked, so only what cannot run a
//! program on the Mac is opened in its app: web and mail links, folders,
//! and documents of the kinds in [DOCUMENTS]. Anything else is shown in the
//! Finder. (Web pages, local HTML and SVG files among them, may run script,
//! but only inside the browser's sandbox, as any web page does.)

use std::path::Path;

use objc2_app_kit::NSWorkspace;
use objc2_foundation::NSString;

use super::App;
use crate::links::{ClickTarget, FileTarget};

/// Kinds of file, by extension, that open in their default app: text,
/// source code, data, images, PDF, audio and video, and office documents
/// without macros. HTML and SVG open in the browser, where their scripts
/// run inside its sandbox and not as programs on the Mac. Kinds whose
/// usual app runs them (shell scripts, Python,
/// .command, apps, installers, disk images, Terminal settings, internet
/// location files) are left out, as is anything without an extension.
const DOCUMENTS: &[&str] = &[
    // Text and data.
    "txt",
    "text",
    "md",
    "markdown",
    "rst",
    "adoc",
    "org",
    "log",
    "csv",
    "tsv",
    "json",
    "jsonl",
    "ndjson",
    "yaml",
    "yml",
    "toml",
    "xml",
    "ini",
    "cfg",
    "conf",
    "properties",
    "lock",
    "diff",
    "patch",
    "tex",
    "bib",
    "sql",
    "graphql",
    "proto",
    // Source code.
    "rs",
    "c",
    "h",
    "cc",
    "cpp",
    "cxx",
    "hh",
    "hpp",
    "hxx",
    "m",
    "mm",
    "swift",
    "go",
    "java",
    "kt",
    "kts",
    "scala",
    "cs",
    "fs",
    "zig",
    "dart",
    "ex",
    "exs",
    "erl",
    "hs",
    "ml",
    "mli",
    "clj",
    "cljs",
    "elm",
    "jl",
    "lua",
    "r",
    "nix",
    "tf",
    "cmake",
    "mk",
    "gradle",
    "js",
    "mjs",
    "cjs",
    "ts",
    "tsx",
    "jsx",
    "vue",
    "svelte",
    "css",
    "scss",
    "sass",
    "less",
    "html",
    "htm",
    // Images.
    "png",
    "jpg",
    "jpeg",
    "gif",
    "heic",
    "heif",
    "webp",
    "avif",
    "tif",
    "tiff",
    "bmp",
    "ico",
    "icns",
    "svg",
    "psd",
    // Documents and media.
    "pdf",
    "rtf",
    "docx",
    "xlsx",
    "pptx",
    "pages",
    "numbers",
    "key",
    "odt",
    "ods",
    "odp",
    "epub",
    "mp3",
    "m4a",
    "aac",
    "wav",
    "aiff",
    "flac",
    "mp4",
    "m4v",
    "mov",
];

impl App {
    pub fn open_target(&self, target: &ClickTarget) {
        match target {
            ClickTarget::Url(url) => self.open_link(url),
            ClickTarget::File(file) => self.open_file(file),
        }
    }

    /// Opens a link the user Command-clicked: a web or mail link in its
    /// default app, a file link by showing the file in the Finder. Links of
    /// any other kind are refused: a program's output could otherwise make
    /// an innocent-looking word open an app or a custom URL scheme.
    pub fn open_link(&self, url: &str) {
        match link_kind(url) {
            LinkKind::Refused => {
                eprintln!("tern: not opening {url}: only web, mail and file links open");
            }
            LinkKind::Reveal => self.desktop.reveal_url(url),
            LinkKind::Open => {
                if !self.desktop.open_url(url) {
                    eprintln!("tern: nothing opens {url}");
                }
            }
        }
    }

    /// Opens a resolved local file or folder Command-clicked in a pane:
    /// with the open-command when one is set, else a folder or a document
    /// in its default app; anything else is shown in the Finder.
    pub fn open_file(&self, target: &FileTarget) {
        let kind = path_kind(&target.path);
        match file_action(target, kind, self.config().open_command.as_deref()) {
            FileAction::Command(argv) => {
                if let Err(e) = self.desktop.run(&argv) {
                    eprintln!("tern: open-command {}: {e}", argv[0]);
                    self.desktop.reveal_file(&target.path);
                }
            }
            FileAction::Open => {
                if !self.desktop.open_file(&target.path) {
                    self.desktop.reveal_file(&target.path);
                }
            }
            FileAction::Reveal => self.desktop.reveal_file(&target.path),
        }
    }
}

/// What a Command-clicked path is, as far as opening it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathKind {
    Folder,
    /// A folder the Finder shows as one file: an app, an installer, a
    /// plug-in...
    Package,
    File,
    Missing,
}

fn path_kind(path: &Path) -> PathKind {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => {
            let package = NSWorkspace::sharedWorkspace()
                .isFilePackageAtPath(&NSString::from_str(&path.to_string_lossy()));
            if package {
                PathKind::Package
            } else {
                PathKind::Folder
            }
        }
        Ok(_) => PathKind::File,
        Err(_) => PathKind::Missing,
    }
}

/// What Command-click does with a file or folder.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FileAction {
    /// Runs the open-command: these arguments, no shell.
    Command(Vec<String>),
    /// Opens it in its default app.
    Open,
    /// Shows it in the Finder.
    Reveal,
}

fn file_action(target: &FileTarget, kind: PathKind, open_command: Option<&str>) -> FileAction {
    let default_app = match kind {
        PathKind::Folder => FileAction::Open,
        PathKind::File if is_document(&target.path) => FileAction::Open,
        PathKind::Package | PathKind::File | PathKind::Missing => FileAction::Reveal,
    };
    let Some(template) = open_command else {
        return default_app;
    };
    let tokens = split_argv(template);
    let Some(program) = tokens.first() else {
        return default_app;
    };
    // The clicked file is only ever an argument, never the program.
    if program.contains("{file}") {
        eprintln!("tern: open-command: {{file}} cannot be the program; showing the file instead");
        return FileAction::Reveal;
    }
    // open(1) without an app of its own hands the file to its default app,
    // as Tern would.
    let picks_app = |t: &String| matches!(t.as_str(), "-a" | "-b" | "-e" | "-t");
    if Path::new(program).file_name().is_some_and(|n| n == "open")
        && !tokens.iter().skip(1).any(picks_app)
        && default_app == FileAction::Reveal
    {
        return FileAction::Reveal;
    }
    FileAction::Command(expand_open_command(&tokens, target))
}

fn is_document(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| DOCUMENTS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Puts the file, line and column into the open-command's arguments, each
/// placeholder in one pass, so a path that itself contains "{line}" stays
/// as it is. Without {file} anywhere, the file goes last.
fn expand_open_command(tokens: &[String], target: &FileTarget) -> Vec<String> {
    let file = target.path.to_string_lossy();
    let line = target.line.unwrap_or(1).to_string();
    let col = target.col.unwrap_or(1).to_string();
    let mut saw_file = false;
    let mut out: Vec<String> = tokens
        .iter()
        .map(|tok| {
            let mut expanded = String::with_capacity(tok.len());
            let mut rest = tok.as_str();
            while let Some(at) = rest.find('{') {
                expanded.push_str(&rest[..at]);
                rest = &rest[at..];
                let (value, len) = if rest.starts_with("{file}") {
                    saw_file = true;
                    (&*file, 6)
                } else if rest.starts_with("{line}") {
                    (line.as_str(), 6)
                } else if rest.starts_with("{col}") {
                    (col.as_str(), 5)
                } else {
                    ("{", 1)
                };
                expanded.push_str(value);
                rest = &rest[len..];
            }
            expanded.push_str(rest);
            expanded
        })
        .collect();
    if !saw_file {
        out.push(file.into_owned());
    }
    out
}

fn split_argv(s: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut in_token = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (None, _) if c.is_whitespace() => {
                if in_token {
                    args.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            (None, '"' | '\'') => {
                quote = Some(c);
                in_token = true;
            }
            _ => {
                in_token = true;
                cur.push(if c == '\\' {
                    chars.next().unwrap_or('\\')
                } else {
                    c
                });
            }
        }
    }
    if in_token {
        args.push(cur);
    }
    args
}

/// What Command-click does with a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinkKind {
    /// Opened in its default app.
    Open,
    /// Shown in the Finder rather than opened, which could run it.
    Reveal,
    Refused,
}

fn link_kind(url: &str) -> LinkKind {
    let scheme = url.split_once(':').map_or("", |(s, _)| s);
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" | "mailto" | "ftp" => LinkKind::Open,
        "file" => LinkKind::Reveal,
        _ => LinkKind::Refused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_mail_and_file_links_open() {
        assert_eq!(link_kind("https://example.com/a:b"), LinkKind::Open);
        assert_eq!(link_kind("HTTP://example.com"), LinkKind::Open);
        assert_eq!(link_kind("mailto:a@b.c"), LinkKind::Open);
        assert_eq!(
            link_kind("file:///Applications/Calculator.app"),
            LinkKind::Reveal
        );
        assert_eq!(link_kind("x-custom://run"), LinkKind::Refused);
        assert_eq!(link_kind("javascript:alert(1)"), LinkKind::Refused);
        assert_eq!(link_kind("no scheme"), LinkKind::Refused);
    }

    fn target(path: &str) -> FileTarget {
        FileTarget {
            path: path.into(),
            line: Some(18),
            col: Some(4),
        }
    }

    fn command(argv: &[&str]) -> FileAction {
        FileAction::Command(argv.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn open_command_expands_placeholders_without_shell() {
        let t = target("/tmp/a b$c.rs");
        let expand = |template: &str| expand_open_command(&split_argv(template), &t);
        assert_eq!(
            expand("zed {file}:{line}:{col}"),
            vec!["zed", "/tmp/a b$c.rs:18:4"]
        );
        assert_eq!(expand("code -g"), vec!["code", "-g", "/tmp/a b$c.rs"]);
        // A path with a placeholder's name in it is left as it is.
        let odd = target("/tmp/{line}{col}.txt");
        assert_eq!(
            expand_open_command(&split_argv("ed {file} +{line} {x}"), &odd),
            vec!["ed", "/tmp/{line}{col}.txt", "+18", "{x}"]
        );
    }

    #[test]
    fn only_documents_and_folders_open_in_their_app() {
        for doc in [
            "/p/notes.txt",
            "/p/README.MD",
            "/p/main.rs",
            "/p/shot.png",
            "/p/a.pdf",
        ] {
            assert_eq!(
                file_action(&target(doc), PathKind::File, None),
                FileAction::Open,
                "{doc}"
            );
        }
        for runnable in [
            "/p/run.sh",
            "/p/tool",
            "/p/script.py",
            "/p/setup.command",
            "/p/x.tool",
            "/p/app.jar",
            "/p/Prefs.terminal",
            "/p/site.webloc",
            "/p/x.fileloc",
            "/p/installer.pkg",
            "/p/image.dmg",
            "/p/.zshrc",
        ] {
            assert_eq!(
                file_action(&target(runnable), PathKind::File, None),
                FileAction::Reveal,
                "{runnable}"
            );
        }
        assert_eq!(
            file_action(&target("/p/src"), PathKind::Folder, None),
            FileAction::Open
        );
        assert_eq!(
            file_action(&target("/p/Thing.app"), PathKind::Package, None),
            FileAction::Reveal
        );
        assert_eq!(
            file_action(&target("/p/gone.txt"), PathKind::Missing, None),
            FileAction::Reveal
        );
    }

    #[test]
    fn the_open_command_gets_the_file_as_an_argument_only() {
        let editor = Some("zed {file}:{line}");
        // Whatever the file, the user's editor opens it.
        for kind in [PathKind::File, PathKind::Folder, PathKind::Package] {
            assert_eq!(
                file_action(&target("/p/run.sh"), kind, editor),
                command(&["zed", "/p/run.sh:18"])
            );
        }
        // The file can never be the program.
        for template in ["{file}", "{file} --flag", "/bin/{file}", "\"{file}\""] {
            assert_eq!(
                file_action(&target("/p/run.sh"), PathKind::File, Some(template)),
                FileAction::Reveal,
                "{template}"
            );
        }
        // open(1) by itself is the default app again; with an app named,
        // it is that app.
        assert_eq!(
            file_action(&target("/p/run.sh"), PathKind::File, Some("open {file}")),
            FileAction::Reveal
        );
        assert_eq!(
            file_action(
                &target("/p/notes.txt"),
                PathKind::File,
                Some("/usr/bin/open {file}")
            ),
            command(&["/usr/bin/open", "/p/notes.txt"])
        );
        assert_eq!(
            file_action(
                &target("/p/run.sh"),
                PathKind::File,
                Some("open -a Zed {file}")
            ),
            command(&["open", "-a", "Zed", "/p/run.sh"])
        );
        // An empty setting is no setting.
        assert_eq!(
            file_action(&target("/p/run.sh"), PathKind::File, Some("  ")),
            FileAction::Reveal
        );
    }
}
