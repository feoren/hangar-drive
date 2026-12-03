//! The registry keys of the context menu, built from the synced folders (pure: no registry and
//! no file system access here).
//!
//! Per verb a key below `Software\Classes` with
//! - `MUIVerb`: the text, in the app's language (the registry knows no language per user; a
//!   resource string `@file,-id` would need a resource DLL of the app's own, so the app writes
//!   the text again when the language changes),
//! - `Icon`: the program, so the entry carries the app's icon,
//! - `AppliesTo`: an Advanced Query Syntax condition on `System.ItemPathDisplay`, so the entry
//!   shows only for the synced folders and what lies in them ([`applies_to`]),
//! - `MultiSelectModel` `Single`: shown for one selected item only, so a selection never starts
//!   the app once per item,
//! - `command\(Default)`: `"<program>" <switch> "%1"`, the program quoted (CWE-428) and the item
//!   as one argument; neither can hold a `"` on Windows.

use std::path::{Path, PathBuf};

use super::args::{SHOW, VERSIONS};

/// Every verb key the app owns, below `Software\Classes`: files (`*`) get both verbs, folders
/// (`Directory`) only "Show". The `HangarDrive.` prefix keeps the verb names apart from every
/// other program's. The uninstaller removes the same keys (windows/hooks.nsh).
pub const OWNED_VERBS: [&str; 3] = [
    r"*\shell\HangarDrive.Show",
    r"*\shell\HangarDrive.Versions",
    r"Directory\shell\HangarDrive.Show",
];

/// The subkey of a verb that holds its command line.
pub const COMMAND: &str = "command";

/// One registry key with its string values (`""` is the default value), sorted by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub path: String,
    pub values: Vec<(String, String)>,
}

/// The menu texts in the app's language.
#[derive(Debug, Clone)]
pub struct Texts {
    pub show: String,
    pub versions: String,
}

/// The `AppliesTo` condition for `roots`: per folder, the folder itself (`:=`, equal) or an item
/// whose path starts with the folder and a backslash (`:~<`, starts with), so a sibling such as
/// `Docs 2` stays out of `Docs`. The clauses are joined with `OR` in capitals and each one is in
/// parentheses, since AQS binds `AND` and `OR` from left to right. AQS compares without regard
/// to case ("Using Advanced Query Syntax programmatically", learn.microsoft.com). The docs do not
/// say how a quote inside a quoted value is escaped; a Windows path holds none, so a root with
/// one is left out rather than guessed at. `None` without a folder.
pub fn applies_to(roots: &[String]) -> Option<String> {
    let clauses: Vec<String> = roots
        .iter()
        .map(|root| root.trim_end_matches(['\\', '/']))
        .filter(|root| !root.is_empty() && !root.contains('"'))
        .map(|root| {
            format!(r#"(System.ItemPathDisplay:="{root}" OR System.ItemPathDisplay:~<"{root}\")"#)
        })
        .collect();
    (!clauses.is_empty()).then(|| clauses.join(" OR "))
}

/// The keys for `roots` (display paths, [`root_forms`]), started as `exe`; none without a folder,
/// which removes the entries. A program path with a quote cannot be quoted, and one with a `%`
/// would be read by the shell as a parameter (`%1`, `%V`, `%*`) or a variable in the command
/// line: neither gets entries.
pub fn desired(roots: &[String], exe: &str, texts: &Texts) -> Vec<Key> {
    let Some(condition) = applies_to(roots) else {
        return Vec::new();
    };
    if exe.is_empty() || exe.contains(['"', '%']) {
        return Vec::new();
    }
    let verbs = [
        (OWNED_VERBS[0], texts.show.as_str(), SHOW),
        (OWNED_VERBS[1], texts.versions.as_str(), VERSIONS),
        (OWNED_VERBS[2], texts.show.as_str(), SHOW),
    ];
    let mut keys = Vec::with_capacity(verbs.len() * 2);
    for (path, text, switch) in verbs {
        keys.push(Key {
            path: path.to_owned(),
            values: vec![
                ("AppliesTo".to_owned(), condition.clone()),
                ("Icon".to_owned(), exe.to_owned()),
                ("MUIVerb".to_owned(), text.to_owned()),
                ("MultiSelectModel".to_owned(), "Single".to_owned()),
            ],
        });
        keys.push(Key {
            path: format!(r"{path}\{COMMAND}"),
            values: vec![(String::new(), format!("\"{exe}\" {switch} \"%1\""))],
        });
    }
    keys
}

/// The display forms of the synced folders the condition names: each path as the engine keeps
/// it and, where it differs, its canonical form (from `canonical`) without the verbatim prefix,
/// so a folder kept through a mapped drive or with other letter case still matches what
/// Explorer shows. Without duplicates (compared without regard to case) and sorted, so the same
/// folders always give the same value.
pub fn root_forms(paths: &[String], canonical: impl Fn(&Path) -> Option<PathBuf>) -> Vec<String> {
    let mut forms: Vec<String> = Vec::new();
    for path in paths {
        let resolved = canonical(Path::new(path)).map(|c| display_form(&c));
        for form in std::iter::once(path.clone()).chain(resolved) {
            let form = form.trim_end_matches(['\\', '/']).to_owned();
            let lower = form.to_lowercase();
            if !form.is_empty() && !forms.iter().any(|f| f.to_lowercase() == lower) {
                forms.push(form);
            }
        }
    }
    forms.sort_by_key(|form| form.to_lowercase());
    forms
}

/// A canonical path as Explorer shows it: `\\?\C:\x` as `C:\x`, `\\?\UNC\server\share` as
/// `\\server\share`.
fn display_form(canonical: &Path) -> String {
    let text = canonical.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts() -> Texts {
        Texts {
            show: "In Hangar Drive zeigen".into(),
            versions: "Frühere Versionen".into(),
        }
    }

    const EXE: &str = r"C:\Users\A B\AppData\Local\Hangar Drive\hangar-drive.exe";

    #[test]
    fn the_condition_names_each_folder_and_what_lies_in_it() {
        assert_eq!(applies_to(&[]), None);
        assert_eq!(
            applies_to(&[r"C:\Users\Jörg Müller\Hangar Drive".to_owned()]).unwrap(),
            r#"(System.ItemPathDisplay:="C:\Users\Jörg Müller\Hangar Drive" OR System.ItemPathDisplay:~<"C:\Users\Jörg Müller\Hangar Drive\")"#
        );
        let two = applies_to(&[
            r"D:\Docs\".to_owned(),
            r"\\nas\share\Fotos (2026)".to_owned(),
        ])
        .unwrap();
        assert_eq!(
            two,
            concat!(
                r#"(System.ItemPathDisplay:="D:\Docs" OR System.ItemPathDisplay:~<"D:\Docs\")"#,
                " OR ",
                r#"(System.ItemPathDisplay:="\\nas\share\Fotos (2026)" OR System.ItemPathDisplay:~<"\\nas\share\Fotos (2026)\")"#,
            )
        );
        // Words of the syntax inside a name stay inside its quotes; a quote, which no Windows
        // path holds, would end them, so such a root is left out.
        let odd = applies_to(&[r"C:\A OR B AND NOT C".to_owned()]).unwrap();
        assert!(odd.starts_with(r#"(System.ItemPathDisplay:="C:\A OR B AND NOT C" OR"#));
        assert_eq!(
            applies_to(&[r#"C:\A" OR "B"#.to_owned(), r"\".to_owned(), String::new()]),
            None
        );
    }

    #[test]
    fn every_verb_gets_its_text_condition_icon_and_quoted_command() {
        let keys = desired(&[r"C:\Daten".to_owned()], EXE, &texts());
        let paths: Vec<&str> = keys.iter().map(|k| k.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                r"*\shell\HangarDrive.Show",
                r"*\shell\HangarDrive.Show\command",
                r"*\shell\HangarDrive.Versions",
                r"*\shell\HangarDrive.Versions\command",
                r"Directory\shell\HangarDrive.Show",
                r"Directory\shell\HangarDrive.Show\command",
            ]
        );
        let condition = applies_to(&[r"C:\Daten".to_owned()]).unwrap();
        assert_eq!(
            keys[2].values,
            vec![
                ("AppliesTo".to_owned(), condition),
                ("Icon".to_owned(), EXE.to_owned()),
                ("MUIVerb".to_owned(), "Frühere Versionen".to_owned()),
                ("MultiSelectModel".to_owned(), "Single".to_owned()),
            ]
        );
        assert_eq!(
            keys[1].values,
            vec![(String::new(), format!(r#""{EXE}" --explorer-show "%1""#))]
        );
        assert_eq!(
            keys[3].values[0].1,
            format!(r#""{EXE}" --explorer-versions "%1""#)
        );
        assert_eq!(keys[4].values[2].1, "In Hangar Drive zeigen");
        // Every key lies below a verb the app owns, and the values are sorted by name.
        for key in &keys {
            assert!(
                OWNED_VERBS
                    .iter()
                    .any(|verb| key.path == *verb || key.path == format!(r"{verb}\{COMMAND}")),
                "{}",
                key.path
            );
            let mut sorted = key.values.clone();
            sorted.sort();
            assert_eq!(sorted, key.values);
        }
    }

    #[test]
    fn without_folders_or_with_an_unquotable_program_there_are_no_entries() {
        assert!(desired(&[], EXE, &texts()).is_empty());
        assert!(desired(&[r"C:\Daten".to_owned()], r#"C:\a"b.exe"#, &texts()).is_empty());
        assert!(desired(&[r"C:\Daten".to_owned()], "", &texts()).is_empty());
        // A `%` in the program's path would become a parameter or a variable of the command.
        for percent in [
            r"C:\Users\100%\hangar-drive.exe",
            r"C:\%1\hangar-drive.exe",
            r"C:\%USERPROFILE%\hangar-drive.exe",
        ] {
            assert!(
                desired(&[r"C:\Daten".to_owned()], percent, &texts()).is_empty(),
                "{percent}"
            );
        }
    }

    // The uninstaller removes exactly the verbs the app writes (the hook's update-mode rule is
    // checked in cleanup.rs).
    #[test]
    fn the_uninstaller_removes_every_owned_verb_and_nothing_else() {
        let hook = include_str!("../../windows/hooks.nsh");
        let removed: Vec<&str> = hook
            .lines()
            .map(str::trim)
            .filter_map(|line| line.strip_prefix("DeleteRegKey HKCU "))
            .collect();
        let expected: Vec<String> = OWNED_VERBS
            .iter()
            .map(|verb| format!(r#""Software\Classes\{verb}""#))
            .collect();
        assert_eq!(removed, expected);
    }

    #[test]
    fn root_forms_add_the_canonical_form_once() {
        let canonical = |path: &Path| -> Option<PathBuf> {
            match path.to_str()? {
                r"Z:\Docs" => Some(PathBuf::from(r"\\?\UNC\nas\share\Docs")),
                r"c:\users\a\fotos" => Some(PathBuf::from(r"\\?\C:\Users\A\Fotos")),
                r"C:\Users\A\Musik" => Some(PathBuf::from(r"\\?\C:\Users\A\Musik")),
                _ => None,
            }
        };
        let forms = root_forms(
            &[
                r"Z:\Docs".to_owned(),
                r"c:\users\a\fotos".to_owned(),
                r"C:\Users\A\Musik\".to_owned(),
                r"D:\Gone".to_owned(),
            ],
            canonical,
        );
        assert_eq!(
            forms,
            [
                r"\\nas\share\Docs",
                r"c:\users\a\fotos",
                r"C:\Users\A\Musik",
                r"D:\Gone",
                r"Z:\Docs",
            ]
        );
        assert!(root_forms(&[], canonical).is_empty());
    }
}
