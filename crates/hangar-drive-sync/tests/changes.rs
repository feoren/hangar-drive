//! A folder's recent changes through the engine (UX 9.5, ADR 0001, amendment "recent changes per
//! folder"): file by file with the device's name from the verified list, in pages that continue
//! exactly, and a deleted file that comes back through the trash's restore with its rules.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use hangar_drive_protocol::ids::{base64url, DeviceId};
use hangar_drive_sync::api::{ApiResult, ChangeEntry, ChangeKind, RestoreOutcome, TreeNodeKind};
use hangar_drive_sync::changes::{Limits, PAGE};
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings};
use hangar_drive_sync::error::SyncError;
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom, ServerState,
};
use hangar_drive_sync::ports::FileSystem;

type Disks = Rc<RefCell<BTreeMap<PathBuf, Arc<MemFs>>>>;

fn core(shared: &Rc<RefCell<ServerState>>, disks: &Disks, clock: &ManualClock) -> EngineCore {
    let server = Rc::clone(shared);
    let disks = Rc::clone(disks);
    let ports = EnginePorts {
        store: Box::new(MemStore::new()),
        keychain: Box::new(MemKeychain::default()),
        clock: Box::new(clock.clone()),
        entropy: Box::new(SeededRandom::new(5)),
        fs: Box::new(move |path: &Path| {
            let fs = disks
                .borrow_mut()
                .entry(path.to_path_buf())
                .or_insert_with(|| Arc::new(MemFs::new(true)))
                .clone();
            let events = Box::new(fs.clone()) as Box<dyn hangar_drive_sync::watch::ChangeSource>;
            Ok((Box::new(fs) as Box<dyn FileSystem>, Some(events)))
        }),
        server: Box::new(move |config, identity| {
            let device = identity.map_or(DeviceId::from_bytes([0; 16]), |i| i.device);
            Ok(Box::new(MemServer::connect_pinned(&server, device, config.pin)) as Box<_>)
        }),
        roots: Box::new(|path: &Path, _: &[PathBuf]| Ok(path.to_path_buf())),
    };
    EngineCore::open(ports, EngineSettings::default()).unwrap()
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

struct Setup {
    a: EngineCore,
    disk: Arc<MemFs>,
    clock: ManualClock,
    folder: String,
    _disks: Disks,
}

impl Setup {
    /// Lets the engine publish what changed on the disk, as one head.
    fn settle(&mut self) {
        for _ in 0..2 {
            self.clock.advance(20_000);
            self.a.tick();
        }
    }

    fn rows(&mut self) -> Vec<ChangeEntry> {
        self.a
            .get_changes(&self.folder, None, PAGE)
            .unwrap()
            .entries
    }
}

/// One device "Laptop" with the folder "Docs" and three heads: two files, then one changed, one
/// renamed and a third added, then one deleted.
fn history() -> Setup {
    let shared = MemServer::new_shared();
    let disks: Disks = Rc::default();
    let clock = ManualClock::at(1_795_651_200_000);
    let mut a = core(&shared, &disks, &clock);
    let link = format!("http://localhost:8080/join#{}", base64url(&[9; 16]));
    let ApiResult::Ok(code) = a.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(a.confirm_recovery_group(&group).unwrap());
    let folder = a.add_folder("mem:/a/Docs", "Docs").unwrap();
    let disk = disks.borrow()[&PathBuf::from("mem:/a/Docs")].clone();
    let mut s = Setup {
        a,
        disk,
        clock,
        folder,
        _disks: disks,
    };
    s.disk.user_mkdir(&p(&["Projekte"]));
    s.disk
        .user_write(&p(&["Projekte", "Bericht.docx"]), b"first");
    s.disk.user_write(&p(&["Plan.xlsx"]), b"plan");
    s.settle();
    s.disk
        .user_write(&p(&["Projekte", "Bericht.docx"]), b"second");
    s.disk.user_rename(&p(&["Plan.xlsx"]), &p(&["Plan 2.xlsx"]));
    s.disk.user_write(&p(&["Notizen.txt"]), b"notes");
    s.settle();
    s.disk.user_delete(&p(&["Notizen.txt"]));
    s.settle();
    s
}

#[test]
fn every_change_is_a_row_with_the_device_and_the_newest_first() {
    let mut s = history();
    let rows = s.rows();
    let seen: Vec<(&str, ChangeKind, Option<&str>)> = rows
        .iter()
        .map(|r| (r.path.as_str(), r.change, r.from.as_deref()))
        .collect();
    assert_eq!(
        seen,
        vec![
            ("Notizen.txt", ChangeKind::Deleted, None),
            ("Notizen.txt", ChangeKind::Added, None),
            ("Plan 2.xlsx", ChangeKind::Renamed, Some("Plan.xlsx")),
            ("Projekte/Bericht.docx", ChangeKind::Changed, None),
        ],
        "{rows:#?}"
    );
    assert!(rows.iter().all(|r| r.device == "Laptop"));
    assert!(rows.iter().all(|r| r.kind == TreeNodeKind::File));
    assert!(rows[0].at > rows[1].at, "the newer head comes first");
    // Every row points at the version before its change, which the timeline lists.
    let timeline = s.a.get_timeline(&s.folder, 20).unwrap();
    for row in &rows {
        assert!(timeline.entries.iter().any(|e| e.id == row.before_id));
    }
    // Only the file that is still gone can come back from here.
    assert!(rows[0].trash_id.is_some());
    assert!(rows[1..].iter().all(|r| r.trash_id.is_none()));
    let ids: std::collections::BTreeSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids.len(), rows.len(), "row IDs are unique");
    // The window's JSON shape (`ChangeEntry` in src/backend/types.ts).
    let json = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!(json["change"], "deleted");
    assert_eq!(json["kind"], "file");
    assert!(json["trashId"].is_string() && json["beforeId"].is_string());
    assert!(json["from"].is_null());
    assert!(json["fromName"].is_null());
    let renamed = serde_json::to_value(&rows[2]).unwrap();
    assert_eq!(renamed["change"], "renamed");
    assert_eq!(renamed["from"], "Plan.xlsx");
}

#[test]
fn a_deleted_file_comes_back_through_the_trash_and_loses_its_button() {
    let mut s = history();
    let trash_id = s.rows()[0].trash_id.clone().expect("deleted file");
    // The same ID the trash lists, so the trash's restore takes it.
    let trash = s.a.get_trash(&s.folder, 50).unwrap();
    assert!(trash.iter().any(|t| t.id == trash_id));
    let outcome = s.a.restore_trash(&s.folder, &[trash_id]).unwrap();
    assert!(
        matches!(outcome, RestoreOutcome::Done { count: 1, ref undo_token, .. } if undo_token.is_some()),
        "{outcome:?}"
    );
    s.settle();
    assert_eq!(s.disk.read_all(&p(&["Notizen.txt"])).unwrap(), b"notes");
    let rows = s.rows();
    assert_eq!(
        rows[0].change,
        ChangeKind::Added,
        "the restore is a change too"
    );
    assert!(
        rows.iter().all(|r| r.trash_id.is_none()),
        "the file is back, so no row offers it again"
    );
}

#[test]
fn a_file_that_took_the_name_is_never_replaced_by_the_restore() {
    let mut s = history();
    let trash_id = s.rows()[0].trash_id.clone().expect("deleted file");
    s.disk.user_write(&p(&["Notizen.txt"]), b"newer notes");
    s.settle();
    s.a.restore_trash(&s.folder, &[trash_id]).unwrap();
    s.settle();
    assert_eq!(
        s.disk.read_all(&p(&["Notizen.txt"])).unwrap(),
        b"newer notes"
    );
    let copies: Vec<(Vec<String>, Option<Vec<u8>>)> = s
        .disk
        .snapshot()
        .into_iter()
        .filter(|(path, _)| {
            path.len() == 1 && path[0].starts_with("Notizen (") && path[0].ends_with(").txt")
        })
        .collect();
    assert_eq!(
        copies.len(),
        1,
        "the old one comes back beside it: {:?}",
        s.disk.snapshot().keys()
    );
    assert_eq!(copies[0].1.as_deref(), Some(&b"notes"[..]));
}

#[test]
fn pages_continue_exactly_and_a_foreign_cursor_is_refused() {
    let mut s = history();
    let whole = s.rows();
    let mut paged = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let page =
            s.a.get_changes(&s.folder, cursor.as_deref(), Limits { rows: 1, pairs: 1 })
                .unwrap();
        assert!(page.entries.len() <= 1);
        paged.extend(page.entries);
        pages += 1;
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(paged, whole);
    assert!(pages >= whole.len());
    // A new head meanwhile does not move a cursor that was handed out.
    let first =
        s.a.get_changes(&s.folder, None, Limits { rows: 2, pairs: 5 })
            .unwrap();
    s.disk.user_write(&p(&["Neu.md"]), b"new");
    s.settle();
    let rest =
        s.a.get_changes(&s.folder, first.next.as_deref(), PAGE)
            .unwrap();
    let mut joined = first.entries;
    joined.extend(rest.entries);
    assert_eq!(joined, whole);
    for bad in ["nonsense", &format!("{}:0", "ab".repeat(32))] {
        assert!(matches!(
            s.a.get_changes(&s.folder, Some(bad), PAGE),
            Err(SyncError::Invalid("cursor"))
        ));
    }
}
