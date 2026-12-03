//! Brings the menu's registry keys in line with the wanted ones ([`apply`]), through a port
//! ([`Store`]) so the rule is tested against memory and the real registry only below a test key
//! of its own.
//!
//! Idempotent: when every owned verb key holds exactly the wanted values and nothing else,
//! nothing is written. Otherwise every owned verb key is removed as a whole and the wanted keys
//! are written again, so a value or subkey someone else added below one of them (another
//! `command`, a `DelegateExecute`, a submenu) never survives next to the app's own. Keys outside
//! [`OWNED_VERBS`] are never touched.

use super::menu::{Key, COMMAND, OWNED_VERBS};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("registry: {0}")]
pub struct RegistryError(pub String);

/// What [`apply`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Unchanged,
    Written,
    Removed,
}

/// The values of a key by name, a value of a type other than a string as `None`.
pub type Values = Vec<(String, Option<String>)>;

/// The part of the registry the menu needs, below one base key (`HKCU\Software\Classes`).
pub trait Store {
    /// The values of the key at `path`, sorted by name; `None` when there is no such key.
    fn values(&self, path: &str) -> Result<Option<Values>, RegistryError>;
    /// The names of the subkeys of the key at `path` (which exists).
    fn subkeys(&self, path: &str) -> Result<Vec<String>, RegistryError>;
    /// Creates the key at `path` (and its parents) and sets `values` as strings.
    fn create(&self, path: &str, values: &[(String, String)]) -> Result<(), RegistryError>;
    /// Removes the key at `path` with everything below it; a missing key is no error.
    fn remove_tree(&self, path: &str) -> Result<(), RegistryError>;
}

/// Brings the owned verbs in line with `desired` (keys below [`OWNED_VERBS`] only).
pub fn apply(store: &dyn Store, desired: &[Key]) -> Result<Outcome, RegistryError> {
    if holds_exactly(store, desired)? {
        return Ok(Outcome::Unchanged);
    }
    for verb in OWNED_VERBS {
        store.remove_tree(verb)?;
    }
    for key in desired {
        store.create(&key.path, &key.values)?;
    }
    Ok(if desired.is_empty() {
        Outcome::Removed
    } else {
        Outcome::Written
    })
}

/// Whether every owned verb is as wanted: absent when not wanted, else with exactly the wanted
/// values, one `command` subkey and nothing below that.
fn holds_exactly(store: &dyn Store, desired: &[Key]) -> Result<bool, RegistryError> {
    let wanted = |path: &str| desired.iter().find(|key| key.path == path);
    for verb in OWNED_VERBS {
        let command = format!(r"{verb}\{COMMAND}");
        let actual = store.values(verb)?;
        let (Some(actual), Some(want)) = (actual.as_ref(), wanted(verb)) else {
            if actual.is_some() || wanted(verb).is_some() {
                return Ok(false);
            }
            continue;
        };
        if !same(actual, &want.values) {
            return Ok(false);
        }
        let subkeys = store.subkeys(verb)?;
        if subkeys.len() != 1 || !subkeys[0].eq_ignore_ascii_case(COMMAND) {
            return Ok(false);
        }
        let (Some(actual), Some(want)) = (store.values(&command)?, wanted(&command)) else {
            return Ok(false);
        };
        if !same(&actual, &want.values) || !store.subkeys(&command)?.is_empty() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn same(actual: &[(String, Option<String>)], wanted: &[(String, String)]) -> bool {
    actual.len() == wanted.len()
        && actual
            .iter()
            .zip(wanted)
            .all(|((name, value), (want_name, want_value))| {
                name.eq_ignore_ascii_case(want_name) && value.as_deref() == Some(want_value)
            })
}

/// A key below the base as [`WinStore::probe`] finds it, never following a registry link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    Missing,
    /// The key or a key on the way to it is a registry link (`REG_LINK`).
    Link,
    /// A plain key with these subkeys.
    Key(Vec<String>),
}

/// At most this many keys are looked at below one verb before its removal: the app writes two.
const MAX_KEYS_BELOW: usize = 64;

/// Whether the key at `path` exists and may be removed as a tree: an error when it, a key on the
/// way to it or a key below it is a registry link. `RegDeleteTreeW` opens keys the usual way and
/// so follows a link: an owned verb that someone turned into a link to another key of this user
/// would have that key removed in its place.
fn removable(
    path: &str,
    probe: &dyn Fn(&str) -> Result<Probe, RegistryError>,
) -> Result<bool, RegistryError> {
    let mut pending = vec![path.to_owned()];
    let mut seen = 0;
    while let Some(key) = pending.pop() {
        seen += 1;
        if seen > MAX_KEYS_BELOW {
            return Err(RegistryError(format!("{path} holds too many keys")));
        }
        match probe(&key)? {
            Probe::Missing if key == path => return Ok(false),
            Probe::Missing => {}
            Probe::Link => return Err(RegistryError(format!("{key} is a registry link"))),
            Probe::Key(children) => {
                pending.extend(children.into_iter().map(|child| format!(r"{key}\{child}")));
            }
        }
    }
    Ok(true)
}

/// Tells the shell that associations changed, so an open Explorer window takes the new verbs
/// without a sign-out (`SHChangeNotify`, `SHCNE_ASSOCCHANGED`).
pub fn notify_shell() {
    use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
    // SAFETY: `SHCNE_ASSOCCHANGED` takes no items; both item pointers are null as documented.
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

/// The registry through `windows-registry`, below a base key.
pub struct WinStore {
    base: windows_registry::Key,
}

/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)`: the key or value does not exist.
const NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

impl WinStore {
    /// `HKCU\Software\Classes`, where per-user verbs live (no admin rights needed).
    pub fn user_classes() -> Result<Self, RegistryError> {
        windows_registry::CURRENT_USER
            .create(r"Software\Classes")
            .map(|base| Self { base })
            .map_err(|e| RegistryError(e.to_string()))
    }

    #[cfg(test)]
    pub fn at(base: windows_registry::Key) -> Self {
        Self { base }
    }

    /// The key at `path`, each part opened with `REG_OPTION_OPEN_LINK`, so a link is seen as one
    /// and never followed.
    fn probe(&self, path: &str) -> Result<Probe, RegistryError> {
        let mut current: Option<windows_registry::Key> = None;
        for part in path.split('\\') {
            let next = open_link_itself(current.as_ref().unwrap_or(&self.base), part)?;
            let Some(next) = next else {
                return Ok(Probe::Missing);
            };
            if is_link(&next) {
                return Ok(Probe::Link);
            }
            current = Some(next);
        }
        let key = current.ok_or_else(|| RegistryError("an empty key path".into()))?;
        let names = key.keys().map_err(|e| RegistryError(e.to_string()))?;
        Ok(Probe::Key(names.collect()))
    }
}

/// The subkey `name` of `parent` itself, a link not followed (`REG_OPTION_OPEN_LINK`); `None`
/// when it does not exist.
fn open_link_itself(
    parent: &windows_registry::Key,
    name: &str,
) -> Result<Option<windows_registry::Key>, RegistryError> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{RegOpenKeyExW, KEY_READ, REG_OPTION_OPEN_LINK};
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut handle = std::ptr::null_mut();
    // SAFETY: `parent` is an open key for the call's duration, `wide` is NUL-terminated and
    // outlives the call, and `handle` is a valid place for the opened key.
    let status = unsafe {
        RegOpenKeyExW(
            parent.as_raw(),
            wide.as_ptr(),
            REG_OPTION_OPEN_LINK,
            KEY_READ,
            &mut handle,
        )
    };
    match status {
        ERROR_SUCCESS => {
            // SAFETY: the call succeeded, so `handle` is an open key this function owns; the
            // `Key` closes it once with `RegCloseKey`.
            Ok(Some(unsafe { windows_registry::Key::from_raw(handle) }))
        }
        ERROR_FILE_NOT_FOUND => Ok(None),
        code => Err(RegistryError(format!(
            "opening {name} failed: error {code}"
        ))),
    }
}

/// Whether `key`, opened as itself, is a registry link: it holds `SymbolicLinkValue` of type
/// `REG_LINK`.
fn is_link(key: &windows_registry::Key) -> bool {
    use windows_sys::Win32::System::Registry::REG_LINK;
    matches!(
        key.get_type("SymbolicLinkValue"),
        Ok(windows_registry::Type::Other(kind)) if kind == REG_LINK
    )
}

impl Store for WinStore {
    fn values(&self, path: &str) -> Result<Option<Values>, RegistryError> {
        let key = match self.base.open(path) {
            Ok(key) => key,
            Err(error) if error.code().0 == NOT_FOUND => return Ok(None),
            Err(error) => return Err(RegistryError(error.to_string())),
        };
        let mut values: Values = key
            .values()
            .map_err(|e| RegistryError(e.to_string()))?
            .map(|(name, value)| (name, String::try_from(value).ok()))
            .collect();
        values.sort_by_key(|a| a.0.to_lowercase());
        Ok(Some(values))
    }

    fn subkeys(&self, path: &str) -> Result<Vec<String>, RegistryError> {
        let key = self
            .base
            .open(path)
            .map_err(|e| RegistryError(e.to_string()))?;
        let names = key.keys().map_err(|e| RegistryError(e.to_string()))?;
        Ok(names.collect())
    }

    fn create(&self, path: &str, values: &[(String, String)]) -> Result<(), RegistryError> {
        let key = self
            .base
            .create(path)
            .map_err(|e| RegistryError(e.to_string()))?;
        for (name, value) in values {
            key.set_string(name, value)
                .map_err(|e| RegistryError(e.to_string()))?;
        }
        Ok(())
    }

    fn remove_tree(&self, path: &str) -> Result<(), RegistryError> {
        if !removable(path, &|key| self.probe(key))? {
            return Ok(());
        }
        match self.base.remove_tree(path) {
            Ok(()) => Ok(()),
            Err(error) if error.code().0 == NOT_FOUND => Ok(()),
            Err(error) => Err(RegistryError(error.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::menu::{desired, Texts};
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    /// The registry in memory: key paths compared without regard to case, as in the registry.
    #[derive(Default)]
    struct MemStore {
        keys: Mutex<BTreeMap<String, Values>>,
        writes: Mutex<usize>,
    }

    impl MemStore {
        fn put(&self, path: &str, values: &[(&str, Option<&str>)]) {
            self.keys.lock().unwrap().insert(
                path.to_lowercase(),
                values
                    .iter()
                    .map(|(n, v)| ((*n).to_owned(), v.map(str::to_owned)))
                    .collect(),
            );
        }

        fn paths(&self) -> Vec<String> {
            self.keys.lock().unwrap().keys().cloned().collect()
        }

        fn writes(&self) -> usize {
            *self.writes.lock().unwrap()
        }
    }

    impl Store for MemStore {
        fn values(&self, path: &str) -> Result<Option<Values>, RegistryError> {
            Ok(self
                .keys
                .lock()
                .unwrap()
                .get(&path.to_lowercase())
                .map(|v| {
                    let mut v = v.clone();
                    v.sort_by_key(|a| a.0.to_lowercase());
                    v
                }))
        }

        fn subkeys(&self, path: &str) -> Result<Vec<String>, RegistryError> {
            // A key below a subkey makes that subkey exist, as in the registry.
            let prefix = format!(r"{}\", path.to_lowercase());
            let mut names: Vec<String> = self
                .keys
                .lock()
                .unwrap()
                .keys()
                .filter_map(|k| k.strip_prefix(&prefix))
                .filter_map(|rest| rest.split('\\').next())
                .map(str::to_owned)
                .collect();
            names.dedup();
            Ok(names)
        }

        fn create(&self, path: &str, values: &[(String, String)]) -> Result<(), RegistryError> {
            *self.writes.lock().unwrap() += 1;
            let mut keys = self.keys.lock().unwrap();
            let entry = keys.entry(path.to_lowercase()).or_default();
            for (name, value) in values {
                entry.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
                entry.push((name.clone(), Some(value.clone())));
            }
            Ok(())
        }

        fn remove_tree(&self, path: &str) -> Result<(), RegistryError> {
            let path = path.to_lowercase();
            let below = format!(r"{path}\");
            self.keys
                .lock()
                .unwrap()
                .retain(|k, _| *k != path && !k.starts_with(&below));
            Ok(())
        }
    }

    fn texts(show: &str) -> Texts {
        Texts {
            show: show.into(),
            versions: "Frühere Versionen".into(),
        }
    }

    const EXE: &str = r"C:\Users\A B\AppData\Local\Hangar Drive\hangar-drive.exe";

    fn wanted(roots: &[&str], show: &str) -> Vec<Key> {
        let roots: Vec<String> = roots.iter().map(|r| (*r).to_owned()).collect();
        desired(&roots, EXE, &texts(show))
    }

    #[test]
    fn the_first_sync_writes_and_the_same_folders_write_nothing() {
        let store = MemStore::default();
        // Another program's verb next to ours is left alone throughout.
        store.put(r"*\shell\OtherApp", &[("MUIVerb", Some("Other"))]);
        let keys = wanted(&[r"C:\Docs"], "In Hangar Drive zeigen");
        assert_eq!(apply(&store, &keys), Ok(Outcome::Written));
        assert_eq!(store.writes(), 6);
        assert_eq!(apply(&store, &keys), Ok(Outcome::Unchanged));
        assert_eq!(store.writes(), 6, "nothing written the second time");
        assert!(store.paths().contains(&r"*\shell\otherapp".to_owned()));
    }

    #[test]
    fn a_new_folder_or_language_rewrites_and_no_folder_removes() {
        let store = MemStore::default();
        store.put(r"Directory\shell\OtherApp", &[]);
        apply(&store, &wanted(&[r"C:\Docs"], "In Hangar Drive zeigen")).unwrap();
        let two = wanted(&[r"C:\Docs", r"D:\Fotos Ü"], "In Hangar Drive zeigen");
        assert_eq!(apply(&store, &two), Ok(Outcome::Written));
        assert_eq!(apply(&store, &two), Ok(Outcome::Unchanged));
        let english = wanted(&[r"C:\Docs", r"D:\Fotos Ü"], "Show in Hangar Drive");
        assert_eq!(apply(&store, &english), Ok(Outcome::Written));
        let shown = store
            .values(r"Directory\shell\HangarDrive.Show")
            .unwrap()
            .unwrap();
        assert!(shown.contains(&(
            "MUIVerb".to_owned(),
            Some("Show in Hangar Drive".to_owned())
        )));
        assert_eq!(apply(&store, &[]), Ok(Outcome::Removed));
        assert_eq!(store.paths(), [r"directory\shell\otherapp"]);
        assert_eq!(apply(&store, &[]), Ok(Outcome::Unchanged));
    }

    #[test]
    fn anything_added_below_an_owned_verb_is_replaced() {
        let keys = wanted(&[r"C:\Docs"], "In Hangar Drive zeigen");
        for tamper in [
            // An extra value, a changed command, a value of another type, a planted subkey.
            (r"*\shell\HangarDrive.Show", "Extended", Some("")),
            (r"*\shell\HangarDrive.Show\command", "", Some("calc.exe")),
            (r"*\shell\HangarDrive.Versions", "AppliesTo", None),
            (
                r"Directory\shell\HangarDrive.Show\shell\x",
                "MUIVerb",
                Some("x"),
            ),
            (r"*\shell\HangarDrive.Show\command\x", "", Some("x")),
        ] {
            let store = MemStore::default();
            apply(&store, &keys).unwrap();
            let (path, name, value) = tamper;
            let mut values = store.values(path).unwrap().unwrap_or_default();
            values.retain(|(n, _)| n != name);
            values.push((name.to_owned(), value.map(str::to_owned)));
            store
                .keys
                .lock()
                .unwrap()
                .insert(path.to_lowercase(), values);
            assert_eq!(apply(&store, &keys), Ok(Outcome::Written), "{tamper:?}");
            assert_eq!(apply(&store, &keys), Ok(Outcome::Unchanged), "{tamper:?}");
            assert_eq!(store.paths().len(), 6, "{tamper:?}");
        }
        // A missing command is written again.
        let store = MemStore::default();
        apply(&store, &keys).unwrap();
        store
            .remove_tree(r"*\shell\HangarDrive.Versions\command")
            .unwrap();
        assert_eq!(apply(&store, &keys), Ok(Outcome::Written));
    }

    // A link anywhere on the way to an owned verb or below it stops the removal before
    // `RegDeleteTreeW` could follow it; a plain tree passes, a missing key is nothing to do.
    #[test]
    fn a_registry_link_at_or_below_a_verb_is_never_removed_through() {
        let tree = |links: Vec<&'static str>| {
            move |path: &str| -> Result<Probe, RegistryError> {
                let children: &[&str] = match path {
                    r"*\shell\HangarDrive.Show" => &["command", "shell"],
                    r"*\shell\HangarDrive.Show\shell" => &["x"],
                    r"*\shell\HangarDrive.Show\command" | r"*\shell\HangarDrive.Show\shell\x" => {
                        &[]
                    }
                    _ => return Ok(Probe::Missing),
                };
                if links.iter().any(|link| path.starts_with(link)) {
                    return Ok(Probe::Link);
                }
                Ok(Probe::Key(
                    children.iter().map(|c| (*c).to_owned()).collect(),
                ))
            }
        };
        let verb = r"*\shell\HangarDrive.Show";
        assert_eq!(removable(verb, &tree(vec![])), Ok(true));
        assert_eq!(
            removable(r"*\shell\HangarDrive.Versions", &tree(vec![])),
            Ok(false)
        );
        for link in [
            r"*\shell\HangarDrive.Show",
            r"*\shell\HangarDrive.Show\command",
            r"*\shell\HangarDrive.Show\shell\x",
        ] {
            assert!(removable(verb, &tree(vec![link])).is_err(), "{link}");
        }
        // A tree wider than the app ever writes is not walked to its end.
        let wide = |path: &str| -> Result<Probe, RegistryError> {
            // Two subkeys per key, eight levels deep: 511 keys.
            Ok(Probe::Key(if path.matches('\\').count() < 10 {
                vec!["a".into(), "b".into()]
            } else {
                vec![]
            }))
        };
        assert!(removable(verb, &wide).is_err());
    }

    /// A key of its own below `HKCU\Software`, removed when the test ends however it ends.
    struct TestKey {
        name: String,
    }

    impl TestKey {
        fn new() -> Self {
            use hangar_drive_crypto::Entropy as _;
            let mut bytes = [0u8; 8];
            hangar_drive_crypto::OsEntropy.fill(&mut bytes).unwrap();
            let suffix: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            Self {
                name: format!("HangarDriveTest-{suffix}"),
            }
        }

        fn store(&self) -> WinStore {
            let base = windows_registry::CURRENT_USER
                .create(format!(r"Software\{}", self.name))
                .unwrap();
            WinStore::at(base)
        }

        fn exists(&self) -> bool {
            windows_registry::CURRENT_USER
                .open(format!(r"Software\{}", self.name))
                .is_ok()
        }
    }

    impl Drop for TestKey {
        fn drop(&mut self) {
            // Never more than the test's own key: the name is checked before anything goes.
            if self.name.len() == "HangarDriveTest-".len() + 16
                && self.name.starts_with("HangarDriveTest-")
            {
                if let Ok(software) = windows_registry::CURRENT_USER
                    .options()
                    .read()
                    .write()
                    .open("Software")
                {
                    let _ = software.remove_tree(&self.name);
                }
            }
        }
    }

    // The real registry, below a test key and never below `Software\Classes`: the same rule as
    // in memory, values with spaces, umlauts and quotes as written, and the key gone at the end.
    #[test]
    fn the_real_registry_holds_what_was_written_below_a_test_key() {
        let key = TestKey::new();
        {
            let store = key.store();
            let keys = wanted(
                &[r"C:\Users\Jörg\Hangar Drive", r"\\nas\share\Fotos"],
                "In Hangar Drive zeigen",
            );
            assert_eq!(apply(&store, &keys), Ok(Outcome::Written));
            assert_eq!(apply(&store, &keys), Ok(Outcome::Unchanged));
            for wanted in &keys {
                let actual = store.values(&wanted.path).unwrap().unwrap();
                assert!(same(&actual, &wanted.values), "{}", wanted.path);
            }
            assert_eq!(
                store.subkeys(r"*\shell\HangarDrive.Show").unwrap(),
                [COMMAND]
            );
            // Opened as themselves, the written keys are plain keys, not links.
            assert_eq!(
                store.probe(r"*\shell\HangarDrive.Show"),
                Ok(Probe::Key(vec![COMMAND.to_owned()]))
            );
            assert_eq!(
                store.probe(r"*\shell\HangarDrive.Show\command"),
                Ok(Probe::Key(vec![]))
            );
            assert_eq!(store.probe(r"*\shell\Nothing"), Ok(Probe::Missing));
            assert_eq!(store.probe(r"Nothing\shell\x"), Ok(Probe::Missing));
            // A value added by hand is replaced; no folder removes everything of ours.
            windows_registry::CURRENT_USER
                .create(format!(r"Software\{}\*\shell\HangarDrive.Show", key.name))
                .unwrap()
                .set_string("Extended", "")
                .unwrap();
            assert_eq!(apply(&store, &keys), Ok(Outcome::Written));
            assert_eq!(apply(&store, &keys), Ok(Outcome::Unchanged));
            assert_eq!(apply(&store, &[]), Ok(Outcome::Removed));
            for verb in OWNED_VERBS {
                assert_eq!(store.values(verb).unwrap(), None, "{verb}");
            }
            assert_eq!(apply(&store, &[]), Ok(Outcome::Unchanged));
        }
        assert!(key.exists());
        let name = key.name.clone();
        drop(key);
        assert!(
            windows_registry::CURRENT_USER
                .open(format!(r"Software\{name}"))
                .is_err(),
            "the test key is gone"
        );
    }
}
