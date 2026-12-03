//! The arguments a context menu verb starts the app with, and the item they point at.
//!
//! The arguments come from outside: from the shell, but just as well from any program of this
//! user, which can start the app or send the running one a `WM_COPYDATA` message through the
//! single instance plugin. So [`parse`] takes exactly `<program> <switch> <path>` with one of the
//! two switches, and checks the path as text first: absolute, no `.` or `..`, no part Windows
//! would rewrite, no device or verbatim prefix, no control or invisible character, at most
//! [`MAX_PATH_BYTES`]. [`resolve`] then touches the file system only for a path that lies, as
//! text, inside a synced folder (so a foreign path, a network share or a pipe is never opened),
//! resolves it and checks again that the canonical path lies inside the folder's canonical path
//! (a link or junction inside the folder that leads out is refused). What comes out is a folder
//! ID and a relative path for the window; nothing is executed, opened or changed.

use std::ffi::OsStr;
use std::path::{Component, Path};

use super::Target;
use crate::handover::{invisible, reserved_device, MAX_PATH_BYTES};

/// "Show in Hangar Drive": the folder in the window, an item inside it named.
pub const SHOW: &str = "--explorer-show";
/// "Earlier versions": the history of a file.
pub const VERSIONS: &str = "--explorer-versions";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Show,
    Versions,
}

/// A request as the arguments state it, its path checked as text only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub action: Action,
    pub path: String,
}

/// Why arguments that name an Explorer switch were not taken. None reaches the person: the
/// shell never passes such arguments, so whoever did can do nothing about it in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ArgError {
    #[error("the arguments are not exactly one switch and one path")]
    Shape,
    #[error("the path is too long")]
    TooLong,
    #[error("the path holds a control or invisible formatting character")]
    ControlCharacter,
    #[error("the path is not an absolute local or network path")]
    NotAbsolute,
    #[error("the path holds an empty, relative or ambiguous part")]
    Relative,
}

/// The request in `args` (`args[0]` is the program), as the process got them (`args_os`).
/// `Ok(None)` when no argument is one of the two switches, so every other start goes on as
/// before; an error when one is but the rest is not exactly one path that passes
/// [`check_path`]. An argument that is not Unicode makes the shape wrong: the shell passes
/// Unicode paths only.
pub fn parse<A: AsRef<OsStr>>(args: &[A]) -> Result<Option<Request>, ArgError> {
    let switch_at = |a: &A| a.as_ref() == SHOW || a.as_ref() == VERSIONS;
    if !args.iter().skip(1).any(switch_at) {
        return Ok(None);
    }
    let [_, switch, path] = args else {
        return Err(ArgError::Shape);
    };
    let (Some(switch), Some(path)) = (switch.as_ref().to_str(), path.as_ref().to_str()) else {
        return Err(ArgError::Shape);
    };
    let action = match switch {
        SHOW => Action::Show,
        VERSIONS => Action::Versions,
        _ => return Err(ArgError::Shape),
    };
    check_path(path)?;
    Ok(Some(Request {
        action,
        path: path.to_owned(),
    }))
}

/// An absolute Windows path as the shell passes it for `%1`: a drive path `X:\...` or a network
/// path `\\server\share\...`, never a device or verbatim path (`\\.\`, `\\?\`, `\??\`), a path
/// relative to a drive or to the current folder, or one with an alternate data stream (`:`), a
/// wildcard or a quote. Every part after the root must be a plain name: not empty, not `.` or
/// `..`, not ending in a dot or a space (Windows drops those, so `.. ` would name the parent),
/// and not a reserved device name.
fn check_path(path: &str) -> Result<(), ArgError> {
    if path.len() > MAX_PATH_BYTES {
        return Err(ArgError::TooLong);
    }
    if path.chars().any(|c| c.is_control() || invisible(c)) {
        return Err(ArgError::ControlCharacter);
    }
    let bytes = path.as_bytes();
    let drive = bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
        && matches!(bytes.get(2), Some(b'\\' | b'/'));
    let rest = if drive {
        &path[3..]
    } else if let Some(unc) = path.strip_prefix(r"\\") {
        if unc.starts_with(['?', '.', '\\', '/']) {
            return Err(ArgError::NotAbsolute);
        }
        unc
    } else {
        return Err(ArgError::NotAbsolute);
    };
    if rest.contains([':', '<', '>', '"', '|', '?', '*']) {
        return Err(ArgError::NotAbsolute);
    }
    for part in rest.split(['\\', '/']) {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with(['.', ' '])
            || reserved_device(part)
        {
            return Err(ArgError::Relative);
        }
    }
    Ok(())
}

/// A synced folder: its ID and its local path as the engine keeps it.
#[derive(Debug, Clone)]
pub struct Root {
    pub folder_id: String,
    pub path: String,
}

/// What `request` points at in one of `roots`, or `None`: outside every synced folder as text or
/// once resolved, gone, or not a file for [`Action::Versions`] (module docs).
pub fn resolve(request: &Request, roots: &[Root]) -> Option<Target> {
    let wanted = plain(Path::new(&request.path))?;
    for root in roots {
        let stored = Path::new(&root.path);
        // The stored form first: it needs no file system access. The canonical form covers a
        // folder kept as a mapped drive or with other letter case than Explorer shows. Either
        // way the request's own path is touched only once it lies inside as text.
        let canonical_root = if plain(stored).is_some_and(|root| inside(&wanted, &root)) {
            std::fs::canonicalize(stored).ok()?
        } else {
            let Ok(canonical) = std::fs::canonicalize(stored) else {
                continue;
            };
            if !plain(&canonical).is_some_and(|root| inside(&wanted, &root)) {
                continue;
            }
            canonical
        };
        let target = std::fs::canonicalize(&request.path).ok()?;
        if !inside(&plain(&target)?, &plain(&canonical_root)?) {
            return None;
        }
        let relative = relative_path(&canonical_root, &target)?;
        let file = std::fs::metadata(&target).ok()?.is_file();
        let folder_id = root.folder_id.clone();
        return match request.action {
            Action::Show => Some(Target::Show {
                folder_id,
                path: relative,
                file,
            }),
            Action::Versions => match relative {
                Some(path) if file => Some(Target::Versions { folder_id, path }),
                _ => None,
            },
        };
    }
    None
}

/// `path` as text for [`inside`]: without the verbatim prefix `canonicalize` adds (`\\?\`, and
/// `\\?\UNC\` back to `\\`), `\` as the only separator, no separator at the end; `None` when it
/// is not Unicode.
fn plain(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    let text = match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(text).to_owned(),
    };
    Some(text.replace('/', r"\").trim_end_matches('\\').to_owned())
}

/// Whether `path` is `root` or lies below it ([`plain`] forms), with only ASCII letters folded.
/// NTFS folds case by its own table, and a Unicode fold (`to_lowercase`) equates characters it
/// keeps apart: the Kelvin sign U+212A becomes `k`, the Angstrom sign U+212B `å`, the Ohm sign
/// U+2126 `ω`. With such a fold a sibling `Do\u{212A}umente` would count as inside `Dokumente`
/// and be resolved. Folding less only refuses more: an item whose folder part differs in the
/// case of a letter beyond ASCII is not taken (Explorer passes the names as they are on disk).
fn inside(path: &str, root: &str) -> bool {
    let (path, root) = (path.as_bytes(), root.as_bytes());
    !root.is_empty()
        && path.len() >= root.len()
        && path[..root.len()].eq_ignore_ascii_case(root)
        && (path.len() == root.len() || path[root.len()] == b'\\')
}

/// `target` relative to `root` (both canonical), `/` separated as the engine names items;
/// `Some(None)` for the folder itself, `None` when it does not lie below it or a name is not
/// UTF-8.
fn relative_path(root: &Path, target: &Path) -> Option<Option<String>> {
    let rest = target.strip_prefix(root).ok()?;
    let mut names = Vec::new();
    for component in rest.components() {
        match component {
            Component::Normal(name) => names.push(name.to_str()?),
            _ => return None,
        }
    }
    Some((!names.is_empty()).then(|| names.join("/")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn args(parts: &[&str]) -> Vec<String> {
        std::iter::once(r"C:\Program Files\Hangar Drive\hangar-drive.exe")
            .chain(parts.iter().copied())
            .map(String::from)
            .collect()
    }

    fn dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(".tmp")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn text(path: &Path) -> String {
        path.to_str().unwrap().to_owned()
    }

    #[test]
    fn only_the_two_switches_with_one_path_are_taken() {
        let path = r"C:\Users\marker\Docs\Bericht März 2026.pdf";
        assert_eq!(
            parse(&args(&[SHOW, path])),
            Ok(Some(Request {
                action: Action::Show,
                path: path.into()
            }))
        );
        assert_eq!(
            parse(&args(&[VERSIONS, path])).unwrap().unwrap().action,
            Action::Versions
        );
        // No switch of ours: every other start goes on as before.
        for other in [
            vec![],
            vec!["--autostart"],
            vec!["hangar-drive://pair#AQID"],
            vec!["--explorer-open", path],
            vec!["--EXPLORER-SHOW", path],
            vec!["/explorer-show", path],
        ] {
            assert_eq!(parse(&args(&other)), Ok(None), "{other:?}");
        }
        // A switch of ours in any other shape.
        for shape in [
            vec![SHOW],
            vec![SHOW, path, path],
            vec![SHOW, VERSIONS],
            vec![path, SHOW],
            vec!["--autostart", SHOW, path],
            vec![SHOW, "--explorer-run", path],
        ] {
            assert!(parse(&args(&shape)).is_err(), "{shape:?}");
        }
    }

    #[test]
    fn paths_are_checked_as_text_first() {
        for good in [
            r"C:\Users\marker\Docs",
            r"D:\Daten mit Leerzeichen\Ü ö ä ß\日本\file.txt",
            r"\\nas\share\Docs\a.txt",
            "C:/Users/marker/Docs/a.txt",
        ] {
            assert_eq!(check_path(good), Ok(()), "{good}");
        }
        for (bad, error) in [
            (r"Docs\a.txt", ArgError::NotAbsolute),
            (r"C:Docs\a.txt", ArgError::NotAbsolute),
            (r"\Docs\a.txt", ArgError::NotAbsolute),
            (r"\\?\C:\Users\marker\Docs", ArgError::NotAbsolute),
            (r"\\.\pipe\marker", ArgError::NotAbsolute),
            (r"\??\C:\Users\marker", ArgError::NotAbsolute),
            (r"\\\server\share", ArgError::NotAbsolute),
            (r"C:\Users\marker\a.txt:stream", ArgError::NotAbsolute),
            (r"C:\Users\marker\*.txt", ArgError::NotAbsolute),
            (r#"C:\Users\marker\a" --x"#, ArgError::NotAbsolute),
            (r"C:\Users\marker\Docs\..\..\Windows", ArgError::Relative),
            (r"C:\Users\marker\Docs\.\a.txt", ArgError::Relative),
            (r"C:\Users\marker\Docs\.. \a.txt", ArgError::Relative),
            (r"C:\Users\marker\Docs\a.txt.", ArgError::Relative),
            (r"C:\Users\marker\Docs\\a.txt", ArgError::Relative),
            (r"C:\Users\marker\Docs\", ArgError::Relative),
            (r"C:\Users\marker\Docs\NUL", ArgError::Relative),
            (r"C:\Users\marker\Docs\com1.txt", ArgError::Relative),
            (
                "C:\\Users\\marker\\a\u{202E}txt.exe",
                ArgError::ControlCharacter,
            ),
            ("C:\\Users\\marker\\a\nb", ArgError::ControlCharacter),
            ("C:\\Users\\marker\\a\u{200B}b", ArgError::ControlCharacter),
        ] {
            assert_eq!(check_path(bad), Err(error), "{bad}");
        }
    }

    #[test]
    fn very_long_arguments_are_refused_before_anything_else() {
        let long = format!(r"C:\{}", "a\\".repeat(MAX_PATH_BYTES));
        assert_eq!(
            parse(&args(&[SHOW, &long])),
            Err(ArgError::TooLong),
            "a path over the limit"
        );
        let at_limit = format!(r"C:\{}", "a".repeat(MAX_PATH_BYTES - 3));
        assert_eq!(check_path(&at_limit), Ok(()));
        // A huge argument list with our switch in it is no request either.
        let mut many = args(&[SHOW, r"C:\a"]);
        many.extend(std::iter::repeat_n("x".to_owned(), 10_000));
        assert_eq!(parse(&many), Err(ArgError::Shape));
    }

    // Arguments as the process gets them: one that is not Unicode (an unpaired surrogate) is the
    // wrong shape once a switch is there, and an ordinary start otherwise; nothing panics.
    #[test]
    fn arguments_that_are_not_unicode_are_the_wrong_shape() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt as _;
        let odd = OsString::from_wide(&[u16::from(b'C'), u16::from(b':'), 0x5C, 0xD800]);
        assert!(odd.to_str().is_none());
        let exe = OsString::from(r"C:\Hangar Drive\hangar-drive.exe");
        let list = |parts: &[&OsString]| -> Vec<OsString> {
            std::iter::once(&exe)
                .chain(parts.iter().copied())
                .cloned()
                .collect()
        };
        let show = OsString::from(SHOW);
        let versions = OsString::from(VERSIONS);
        assert_eq!(parse(&list(&[&show, &odd])), Err(ArgError::Shape));
        assert_eq!(parse(&list(&[&versions, &odd])), Err(ArgError::Shape));
        assert_eq!(parse(&list(&[&odd, &show])), Err(ArgError::Shape));
        assert_eq!(
            parse(&list(&[&odd])),
            Ok(None),
            "no switch: an ordinary start"
        );
        // The program's own path may be anything.
        let ok = OsString::from(r"C:\Daten\a.txt");
        let mut odd_exe = list(&[&show, &ok]);
        odd_exe[0] = odd.clone();
        assert!(matches!(parse(&odd_exe), Ok(Some(_))));
        // The app reads its arguments without assuming Unicode, at every place.
        let lib = include_str!("../lib.rs");
        assert!(!lib.contains("env::args()"));
    }

    // Folding case beyond ASCII would take a sibling written with a look-alike sign for the
    // folder and touch it; only ASCII letters are folded, and such a request resolves to
    // nothing before its path is touched.
    #[test]
    fn look_alike_signs_are_not_taken_for_the_folders_letters() {
        for (sign, folder) in [
            (
                "C:\\Users\\marker\\Do\u{212A}umente",
                r"C:\Users\marker\Dokumente",
            ),
            (
                "C:\\Users\\marker\\\u{212B}sa",
                "C:\\Users\\marker\\\u{00C5}sa",
            ),
            (
                "C:\\Users\\marker\\\u{2126}mega",
                "C:\\Users\\marker\\\u{03A9}mega",
            ),
        ] {
            // What a Unicode fold would have said.
            assert_eq!(sign.to_lowercase(), folder.to_lowercase(), "{sign}");
            assert!(!inside(sign, folder), "{sign}");
            assert!(!inside(&format!(r"{sign}\a.txt"), folder), "{sign}");
            let request = Request {
                action: Action::Show,
                path: format!(r"{sign}\a.txt"),
            };
            let roots = [Root {
                folder_id: "f1".into(),
                path: folder.into(),
            }];
            assert_eq!(resolve(&request, &roots), None, "{sign}");
        }
        // ASCII letters still fold, and a verbatim or forward slash form is the same path.
        assert!(inside(
            r"c:\users\MARKER\dokumente\a.txt",
            r"C:\Users\marker\Dokumente"
        ));
        assert!(inside(
            r"C:\Users\marker\Dokumente",
            r"C:\Users\marker\Dokumente"
        ));
        assert!(!inside(
            r"C:\Users\marker\Dokumente 2",
            r"C:\Users\marker\Dokumente"
        ));
        assert_eq!(
            plain(Path::new(r"\\?\C:\Users\marker\Dokumente\")).as_deref(),
            Some(r"C:\Users\marker\Dokumente")
        );
        assert_eq!(
            plain(Path::new(r"\\?\UNC\nas\share\Docs")).as_deref(),
            Some(r"\\nas\share\Docs")
        );
        assert_eq!(
            plain(Path::new("C:/Users/marker")).as_deref(),
            Some(r"C:\Users\marker")
        );
    }

    // A sibling written with the Kelvin sign next to the synced `Dokumente`: on NTFS a folder
    // of its own, never resolved as part of the synced one.
    #[test]
    fn a_sibling_with_a_look_alike_sign_is_refused_on_disk() {
        let base = dir("explorer-lookalike");
        let root = base.join("Dokumente");
        let sibling = base.join("Do\u{212A}umente");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("a.txt"), b"marker").unwrap();
        let roots = [Root {
            folder_id: "f1".into(),
            path: text(&root),
        }];
        assert_eq!(
            resolve(&request(Action::Show, &sibling.join("a.txt")), &roots),
            None
        );
        assert_eq!(resolve(&request(Action::Show, &sibling), &roots), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A folder with a subfolder and a file whose names hold a space and umlauts, and a file
    /// outside the folder.
    struct Fixture {
        base: PathBuf,
        root: PathBuf,
        roots: Vec<Root>,
    }

    fn fixture(name: &str) -> Fixture {
        let base = dir(name);
        let root = base.join("Synced Ordner Ü");
        std::fs::create_dir_all(root.join("Berichte März")).unwrap();
        std::fs::write(root.join("Berichte März").join("Ä b.txt"), b"marker").unwrap();
        std::fs::create_dir_all(base.join("Synced Ordner Ü 2")).unwrap();
        std::fs::write(base.join("Synced Ordner Ü 2").join("x.txt"), b"marker").unwrap();
        std::fs::write(base.join("outside.txt"), b"marker").unwrap();
        let roots = vec![
            Root {
                folder_id: "other".into(),
                path: text(&base.join("elsewhere")),
            },
            Root {
                folder_id: "f1".into(),
                path: text(&root),
            },
        ];
        Fixture { base, root, roots }
    }

    fn request(action: Action, path: &Path) -> Request {
        Request {
            action,
            path: text(path),
        }
    }

    #[test]
    fn an_item_inside_a_synced_folder_resolves_to_its_folder_and_relative_path() {
        let f = fixture("explorer-resolve");
        let file = f.root.join("Berichte März").join("Ä b.txt");
        assert_eq!(
            resolve(&request(Action::Show, &file), &f.roots),
            Some(Target::Show {
                folder_id: "f1".into(),
                path: Some("Berichte März/Ä b.txt".into()),
                file: true,
            })
        );
        assert_eq!(
            resolve(&request(Action::Versions, &file), &f.roots),
            Some(Target::Versions {
                folder_id: "f1".into(),
                path: "Berichte März/Ä b.txt".into(),
            })
        );
        assert_eq!(
            resolve(&request(Action::Show, &f.root), &f.roots),
            Some(Target::Show {
                folder_id: "f1".into(),
                path: None,
                file: false,
            })
        );
        assert_eq!(
            resolve(
                &request(Action::Show, &f.root.join("Berichte März")),
                &f.roots
            ),
            Some(Target::Show {
                folder_id: "f1".into(),
                path: Some("Berichte März".into()),
                file: false,
            })
        );
        // Explorer may show other letter case than the engine keeps.
        let upper = text(&file).to_uppercase();
        assert!(matches!(
            resolve(
                &Request {
                    action: Action::Show,
                    path: upper
                },
                &f.roots
            ),
            Some(Target::Show { .. })
        ));
        let _ = std::fs::remove_dir_all(&f.base);
    }

    #[test]
    fn a_foreign_path_a_folder_or_a_missing_item_is_refused() {
        let f = fixture("explorer-refuse");
        // Outside, and a sibling whose name only starts like the folder's.
        for outside in [
            f.base.join("outside.txt"),
            f.base.join("Synced Ordner Ü 2").join("x.txt"),
            f.base.clone(),
            PathBuf::from(r"C:\Windows\System32\cmd.exe"),
        ] {
            assert_eq!(
                resolve(&request(Action::Show, &outside), &f.roots),
                None,
                "{outside:?}"
            );
        }
        // History only for a file: not for a folder or the root, not for something gone.
        assert_eq!(resolve(&request(Action::Versions, &f.root), &f.roots), None);
        assert_eq!(
            resolve(
                &request(Action::Versions, &f.root.join("Berichte März")),
                &f.roots
            ),
            None
        );
        assert_eq!(
            resolve(&request(Action::Show, &f.root.join("gone.txt")), &f.roots),
            None
        );
        // Without a synced folder nothing resolves.
        let file = f.root.join("Berichte März").join("Ä b.txt");
        assert_eq!(resolve(&request(Action::Show, &file), &[]), None);
        let _ = std::fs::remove_dir_all(&f.base);
    }

    // `..` never gets past `parse`; were it to, the canonical check still keeps it inside.
    #[test]
    fn dot_dot_cannot_leave_the_folder() {
        let f = fixture("explorer-dotdot");
        let escape = format!(r"{}\Berichte März\..\..\outside.txt", text(&f.root));
        assert_eq!(parse(&args(&[SHOW, &escape])), Err(ArgError::Relative));
        let past_parse = Request {
            action: Action::Show,
            path: escape,
        };
        assert_eq!(resolve(&past_parse, &f.roots), None);
        let _ = std::fs::remove_dir_all(&f.base);
    }

    // A junction inside the folder that leads out of it: inside as text, outside once resolved.
    #[test]
    fn a_junction_that_leads_out_of_the_folder_is_refused() {
        let f = fixture("explorer-junction");
        let link = f.root.join("leads out");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&f.base)
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false);
        if made {
            assert_eq!(
                resolve(&request(Action::Show, &link.join("outside.txt")), &f.roots),
                None
            );
            std::fs::remove_dir(&link).unwrap();
        } else {
            eprintln!("mklink /J is not available here; the junction case is not checked");
        }
        let _ = std::fs::remove_dir_all(&f.base);
    }

    // What the shell starts: the command value with `%1` replaced, split the way Windows splits
    // a command line (`CommandLineToArgvW`), is exactly one switch and one path, also for a path
    // with spaces and umlauts.
    #[test]
    fn the_command_line_the_shell_builds_parses_back_into_one_request() {
        fn split(command: &str) -> Vec<String> {
            use windows_sys::Win32::Foundation::LocalFree;
            use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
            let wide: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
            let mut count = 0;
            // SAFETY: `wide` is NUL-terminated and outlives the call; the returned array holds
            // `count` NUL-terminated strings and is freed once with `LocalFree`.
            unsafe {
                let argv = CommandLineToArgvW(wide.as_ptr(), &mut count);
                assert!(!argv.is_null());
                let parts = (0..usize::try_from(count).unwrap())
                    .map(|i| {
                        let arg = *argv.add(i);
                        let len = (0..).take_while(|&n| *arg.add(n) != 0).count();
                        String::from_utf16(std::slice::from_raw_parts(arg, len)).unwrap()
                    })
                    .collect();
                LocalFree(argv.cast());
                parts
            }
        }
        let exe = r"C:\Users\A B\AppData\Local\Hangar Drive\hangar-drive.exe";
        let texts = super::super::menu::Texts {
            show: "In Hangar Drive zeigen".into(),
            versions: "Frühere Versionen".into(),
        };
        let keys = super::super::menu::desired(&[r"C:\Daten Ü".to_owned()], exe, &texts);
        let item = r"C:\Daten Ü\Berichte März\Ä b & c (1).txt";
        for (command_key, action) in [
            (r"*\shell\HangarDrive.Show\command", Action::Show),
            (r"*\shell\HangarDrive.Versions\command", Action::Versions),
            (r"Directory\shell\HangarDrive.Show\command", Action::Show),
        ] {
            let command = &keys.iter().find(|k| k.path == command_key).unwrap().values[0].1;
            let argv = split(&command.replace("%1", item));
            assert_eq!(argv[0], exe);
            assert_eq!(
                parse(&argv),
                Ok(Some(Request {
                    action,
                    path: item.into()
                })),
                "{command}"
            );
        }
    }
}
