//! The two versions of a conflict side by side (UX 7.1, "Vergleichen"): the list offers a
//! comparison only for text and images within their limits, the engine hands out both contents
//! only for a conflict it lists, never for any other path, and "Keep this one" from the
//! comparison keeps and deletes only what the person saw.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use hangar_drive_protocol::ids::{base64url, DeviceId};
use hangar_drive_sync::api::{ApiResult, BackendEvent, ConflictGroup, PairResult, Warning};
use hangar_drive_sync::compare::{
    CompareKind, Compared, Comparison, ImageFormat, KeepRefused, ShownCopy, ShownVersions, Stamp,
    Stamps, Unavailable, LINE_LIMIT, TEXT_LIMIT,
};
use hangar_drive_sync::engine::{EngineCore, EnginePorts, EngineSettings, FULL_SCAN_INTERVAL_MS};
use hangar_drive_sync::error::SyncError;
use hangar_drive_sync::memory::{
    FsCall, ManualClock, MemFs, MemServer, MemStore, SeededRandom, ServerState, SharedKeychain,
};
use hangar_drive_sync::ports::{FileSystem, FsError};

type Disks = Rc<RefCell<BTreeMap<PathBuf, Arc<MemFs>>>>;

struct World {
    shared: Rc<RefCell<ServerState>>,
    disks: Disks,
    clock: ManualClock,
}

impl World {
    fn new() -> Self {
        Self {
            shared: MemServer::new_shared(),
            disks: Rc::default(),
            clock: ManualClock::at(1_795_651_200_000),
        }
    }

    /// A device whose folders live in memory, or for a root outside `mem:` on the real disk
    /// (without a watcher: a full scan finds the changes there).
    fn device(&self, seed: u64) -> EngineCore {
        let server = Rc::clone(&self.shared);
        let disks = Rc::clone(&self.disks);
        let ports = EnginePorts {
            store: Box::new(MemStore::new()),
            keychain: Box::new(SharedKeychain::default()),
            clock: Box::new(self.clock.clone()),
            entropy: Box::new(SeededRandom::new(seed)),
            fs: Box::new(move |path: &Path| {
                if !path.to_string_lossy().starts_with("mem:") {
                    let fs = hangar_drive_sync::localfs::LocalFs::new(path)?;
                    return Ok((Box::new(fs) as Box<dyn FileSystem>, None));
                }
                let fs = disks
                    .borrow_mut()
                    .entry(path.to_path_buf())
                    .or_insert_with(|| Arc::new(MemFs::new(true)))
                    .clone();
                let events =
                    Box::new(fs.clone()) as Box<dyn hangar_drive_sync::watch::ChangeSource>;
                Ok((Box::new(fs) as Box<dyn FileSystem>, Some(events)))
            }),
            server: Box::new(move |_config, identity| {
                let device = identity.map_or(DeviceId::from_bytes([0; 16]), |i| i.device);
                Ok(Box::new(MemServer::connect(&server, device)) as Box<_>)
            }),
            roots: Box::new(|path: &Path, _existing: &[PathBuf]| Ok(path.to_path_buf())),
        };
        EngineCore::open(ports, EngineSettings::default()).unwrap()
    }

    fn disk(&self, path: &str) -> Arc<MemFs> {
        self.disks.borrow()[&PathBuf::from(path)].clone()
    }

    /// Writes a file below the folder at `root`, in memory or on the real disk.
    fn write(&self, root: &str, path: &[&str], data: &[u8]) {
        if root.starts_with("mem:") {
            let disk = self.disk(root);
            for depth in 1..path.len() {
                disk.user_mkdir(&p(&path[..depth]));
            }
            assert!(disk.user_write(&p(path), data));
        } else {
            let file = path.iter().fold(PathBuf::from(root), |dir, n| dir.join(n));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, data).unwrap();
        }
    }

    fn settle(&self, devices: &mut [&mut EngineCore]) {
        for _ in 0..4 {
            self.clock.advance(20_000);
            for d in devices.iter_mut() {
                d.tick();
            }
        }
    }

    /// Lets a full scan run on every device, for a folder on the real disk.
    fn scan(&self, devices: &mut [&mut EngineCore]) {
        self.clock.advance(FULL_SCAN_INTERVAL_MS);
        self.settle(devices);
    }
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

/// Two devices of one account syncing "Docs", B's at `b_root`; `path` written on A as `a` and on
/// B as `b` at the same time, so B keeps its version as the conflict copy. Returns A, B and B's
/// one group.
fn conflict_at(
    world: &World,
    b_root: &str,
    path: &[&str],
    a: &[u8],
    b: &[u8],
) -> (EngineCore, EngineCore, ConflictGroup) {
    let mut first = world.device(1);
    let mut second = world.device(2);
    let link = format!("http://localhost:8080/join#{}", base64url(&[9; 16]));
    let ApiResult::Ok(code) = first.begin_account(&link, "Laptop").unwrap() else {
        panic!("begin");
    };
    let group = code.groups[code.check_group as usize - 1].clone();
    assert!(first.confirm_recovery_group(&group).unwrap());
    let folder = first.add_folder("mem:/a/Docs", "Docs").unwrap();
    world.write("mem:/a/Docs", path, b"start");
    first.tick();
    let offer = first.create_pairing_offer().unwrap();
    assert!(matches!(
        second.start_pairing(&offer.link, "Desktop").unwrap(),
        ApiResult::Ok(_)
    ));
    let request = first
        .tick()
        .into_iter()
        .find_map(|e| match e {
            BackendEvent::PairRequest { request } => Some(request),
            _ => None,
        })
        .expect("pair request");
    first.answer_pair_request(&request.offer_id, true).unwrap();
    world.clock.advance(1_000);
    assert!(second.tick().into_iter().any(|e| matches!(
        e,
        BackendEvent::PairResult {
            result: PairResult::Joined { .. }
        }
    )));
    second.add_account_folder(&folder, b_root).unwrap();
    world.scan(&mut [&mut first, &mut second]);

    world.write("mem:/a/Docs", path, a);
    world.write(b_root, path, b);
    first.tick();
    second.tick();
    world.scan(&mut [&mut first, &mut second]);
    let mut groups = second.list_conflicts();
    assert_eq!(groups.len(), 1, "{groups:?}");
    (first, second, groups.remove(0))
}

fn conflict(
    world: &World,
    name: &str,
    a: &[u8],
    b: &[u8],
) -> (EngineCore, EngineCore, ConflictGroup) {
    conflict_at(world, "mem:/b/Docs", &[name], a, b)
}

fn original_of(group: &ConflictGroup) -> String {
    group
        .versions
        .iter()
        .find(|v| v.original)
        .expect("the original")
        .id
        .clone()
}

fn copy_of(group: &ConflictGroup) -> String {
    group
        .versions
        .iter()
        .find(|v| !v.original)
        .expect("a copy")
        .id
        .clone()
}

fn copy_name(group: &ConflictGroup) -> String {
    group
        .versions
        .iter()
        .find(|v| !v.original)
        .expect("a copy")
        .name
        .clone()
}

/// A PNG signature and an `IHDR` of `w` by `h`, then `tail`: header bytes only, no image data.
fn png(w: u32, h: u32, tail: &[u8]) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(tail);
    b
}

/// A GIF screen of `w` by `h` without frames.
fn gif(w: u16, h: u16) -> Vec<u8> {
    let mut b = b"GIF89a".to_vec();
    b.extend_from_slice(&w.to_le_bytes());
    b.extend_from_slice(&h.to_le_bytes());
    b.extend_from_slice(&[0, 0, 0, 0x3b]);
    b
}

/// What the comparison showed, for "Keep this one" there.
fn shown(group: &ConflictGroup, compared: &Comparison) -> ShownVersions {
    let (Comparison::Text { stamps, .. } | Comparison::Image { stamps, .. }) = compared else {
        panic!("a comparison");
    };
    ShownVersions {
        compared: Some(Compared {
            original: stamps.original.to_hex(),
            other: ShownCopy {
                id: copy_of(group),
                stamp: stamps.other.to_hex(),
            },
        }),
        ..listed(group)
    }
}

/// What the list showed: the group's copies, without stamps.
fn listed(group: &ConflictGroup) -> ShownVersions {
    ShownVersions {
        copies: group
            .versions
            .iter()
            .filter(|v| !v.original)
            .map(|v| v.id.clone())
            .collect(),
        compared: None,
    }
}

#[test]
fn two_texts_are_handed_out_whole() {
    let world = World::new();
    let ours = b"\xef\xbb\xbfmilk\r\nbread\r\n";
    let (_a, b, group) = conflict(&world, "plan.txt", b"milk\neggs\n", ours);
    assert_eq!(group.compare, Some(CompareKind::Text));
    let compared = b.compare_conflict(&group.id, &copy_of(&group)).unwrap();
    // Exactly as on the disk: the window tells a byte order mark and line ends apart itself.
    assert_eq!(
        compared,
        Comparison::Text {
            original: "milk\neggs\n".into(),
            other: "\u{feff}milk\r\nbread\r\n".into(),
            stamps: Stamps {
                original: Stamp::of(b"milk\neggs\n"),
                other: Stamp::of(ours),
            },
        }
    );
}

#[test]
fn two_images_are_handed_out_with_their_formats() {
    let world = World::new();
    let (ours, theirs) = (png(4, 3, b" one"), gif(2, 2));
    let (_a, b, group) = conflict(&world, "photo.png", &ours, &theirs);
    assert_eq!(group.compare, Some(CompareKind::Image));
    let Comparison::Image {
        original,
        other,
        stamps,
    } = b.compare_conflict(&group.id, &copy_of(&group)).unwrap()
    else {
        panic!("images");
    };
    assert_eq!(
        (original.format, original.bytes.as_slice()),
        (ImageFormat::Png, ours.as_slice())
    );
    assert_eq!(
        (other.format, other.bytes.as_slice()),
        (ImageFormat::Gif, theirs.as_slice())
    );
    assert_eq!(stamps.other, Stamp::of(&theirs));
}

// Security review M1: an image that declares more pixels than the limit is never offered nor
// handed out, however small its file; neither is a header without a readable size.
#[test]
fn an_image_declaring_too_many_pixels_is_not_compared() {
    let world = World::new();
    let bomb = png(30_000, 30_000, b"");
    let (_a, b, group) = conflict(&world, "photo.png", &png(4, 3, b""), &bomb);
    assert_eq!(group.compare, None, "the list reads the header");
    assert_eq!(
        b.compare_conflict(&group.id, &copy_of(&group)).unwrap(),
        Comparison::Unavailable(Unavailable::TooLarge)
    );

    let disk = world.disk("mem:/b/Docs");
    let mut broken = png(4, 3, b"");
    broken[12..16].copy_from_slice(b"IDAT");
    assert!(disk.user_write(&p(&[copy_name(&group).as_str()]), &broken));
    assert_eq!(
        b.compare_conflict(&group.id, &copy_of(&group)).unwrap(),
        Comparison::Unavailable(Unavailable::Unsupported)
    );
}

// Other file types keep the list as before: no comparison is offered, and one asked for anyway
// says so instead of handing out bytes.
#[test]
fn other_contents_are_not_compared() {
    let world = World::new();
    let (_a, b, group) = conflict(
        &world,
        "report.docx",
        b"PK\x03\x04\0\0one",
        b"PK\x03\x04\0\0two",
    );
    assert_eq!(group.compare, None);
    assert_eq!(
        b.compare_conflict(&group.id, &copy_of(&group)).unwrap(),
        Comparison::Unavailable(Unavailable::Unsupported)
    );

    // A text against an image is no comparison either.
    let world = World::new();
    let (_a, b, group) = conflict(&world, "mixed.png", &png(4, 3, b""), b"just text");
    assert_eq!(group.compare, None);
    assert_eq!(
        b.compare_conflict(&group.id, &copy_of(&group)).unwrap(),
        Comparison::Unavailable(Unavailable::Unsupported)
    );
}

// Only a listed group and one of its copies can be named; a made-up ID, the original as the
// other side, an item of another group or no hex at all are refused.
#[test]
fn only_a_listed_conflict_and_its_copy_are_read() {
    let world = World::new();
    let (_a, b, group) = conflict(&world, "plan.txt", b"one", b"two");
    let copy = copy_of(&group);
    let original = original_of(&group);
    let (folder, _) = group.id.split_once(':').unwrap();
    let unknown = format!("{folder}:{}", "ab".repeat(16));
    for (group_id, version) in [
        (unknown.as_str(), copy.as_str()),
        (group.id.as_str(), original.as_str()),
        (group.id.as_str(), "ab".repeat(16).as_str()),
        (group.id.as_str(), "not hex"),
        ("no group", copy.as_str()),
    ] {
        let error = b.compare_conflict(group_id, version).unwrap_err();
        assert!(
            matches!(error, SyncError::Invalid(_)),
            "{group_id} {version}: {error:?}"
        );
    }
}

// Showing a conflict in the file manager needs its place only, never its contents.
#[test]
fn a_listed_conflict_is_located_without_reading_it() {
    let world = World::new();
    let (_a, b, group) = conflict_at(&world, "mem:/b/Docs", &["work", "plan.txt"], b"1", b"2");
    assert_eq!(
        b.conflict_location(&group.id).unwrap(),
        (group.folder_id.clone(), "work/plan.txt".to_owned())
    );
    let (folder, _) = group.id.split_once(':').unwrap();
    for unknown in [format!("{folder}:{}", "ab".repeat(16)), "no group".into()] {
        assert!(matches!(
            b.conflict_location(&unknown),
            Err(SyncError::Invalid(_))
        ));
    }
}

// A copy that is now below a directory this device excludes, or below an ignored name (`.git`),
// is not part of a group any more: neither compared nor kept.
#[test]
fn a_copy_in_an_excluded_or_ignored_place_is_refused() {
    let world = World::new();
    let (_a, mut b, group) = conflict_at(&world, "mem:/b/Docs", &["build", "plan.txt"], b"1", b"2");
    // A Cargo `target` signature makes `build` a generated directory; B excludes it.
    world.write(
        "mem:/b/Docs",
        &["build", "CACHEDIR.TAG"],
        b"Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    world.settle(&mut [&mut b]);
    let (folder, ids) = b
        .snapshot()
        .warnings
        .into_iter()
        .find_map(|w| match w {
            Warning::Generated {
                folder_id, entries, ..
            } => Some((
                folder_id,
                entries.into_iter().map(|e| e.id).collect::<Vec<_>>(),
            )),
            _ => None,
        })
        .expect("the generated directory is found");
    b.answer_generated(&folder, &ids, true).unwrap();
    assert!(b.list_conflicts().is_empty());
    let error = b.compare_conflict(&group.id, &copy_of(&group)).unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");

    let world = World::new();
    let (_a, mut b, group) = conflict(&world, "plan.txt", b"1", b"2");
    let disk = world.disk("mem:/b/Docs");
    assert!(disk.user_mkdir(&p(&[".git"])));
    assert!(disk.user_rename(
        &p(&[copy_name(&group).as_str()]),
        &p(&[".git", copy_name(&group).as_str()])
    ));
    world.settle(&mut [&mut b]);
    let error = b.compare_conflict(&group.id, &copy_of(&group)).unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");
    let error = b
        .keep_conflict_version(&group.id, &copy_of(&group), None)
        .unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");
}

// The disk may have changed since the list: a version deleted meanwhile, or grown past its limit.
#[test]
fn a_version_gone_or_grown_since_the_list_is_named() {
    let world = World::new();
    let (_a, b, group) = conflict(&world, "plan.txt", b"one", b"two");
    let copy = group.versions.iter().find(|v| !v.original).unwrap();
    let disk = world.disk("mem:/b/Docs");

    let lines = "x\n".repeat(LINE_LIMIT + 1);
    assert!(disk.user_write(&p(&[copy.name.as_str()]), lines.as_bytes()));
    assert_eq!(
        b.compare_conflict(&group.id, &copy.id).unwrap(),
        Comparison::Unavailable(Unavailable::TooLarge)
    );
    let long = vec![b'a'; usize::try_from(TEXT_LIMIT).unwrap() + 1];
    assert!(disk.user_write(&p(&[copy.name.as_str()]), &long));
    assert_eq!(
        b.compare_conflict(&group.id, &copy.id).unwrap(),
        Comparison::Unavailable(Unavailable::TooLarge)
    );
    assert_eq!(
        b.list_conflicts()[0].compare,
        None,
        "the list sees the size too"
    );

    assert!(disk.user_delete(&p(&[copy.name.as_str()])));
    assert_eq!(
        b.compare_conflict(&group.id, &copy.id).unwrap(),
        Comparison::Unavailable(Unavailable::Gone)
    );
}

// A link put in place of a copy on the real disk is never followed: the version is gone.
#[cfg(unix)]
#[test]
fn a_copy_replaced_by_a_link_is_gone() {
    let dir = hangar_drive_sync::scratch::ScratchDir::new("compare-link");
    let root = dir.path().join("Docs");
    std::fs::create_dir_all(&root).unwrap();
    let root_text = root.to_str().unwrap().to_owned();
    let world = World::new();
    let (_a, b, group) = conflict_at(&world, &root_text, &["plan.txt"], b"one", b"two");
    let copy = root.join(copy_name(&group));
    std::fs::write(dir.path().join("elsewhere.txt"), "outside the folder\n").unwrap();
    std::fs::remove_file(&copy).unwrap();
    std::os::unix::fs::symlink(dir.path().join("elsewhere.txt"), &copy).unwrap();
    assert_eq!(
        b.compare_conflict(&group.id, &copy_of(&group)).unwrap(),
        Comparison::Unavailable(Unavailable::Gone)
    );
}

// "Keep this one" in the comparison: the copy shown takes the original's place.
#[test]
fn keeping_the_shown_copy_writes_what_was_shown() {
    let world = World::new();
    let (mut a, mut b, group) = conflict(&world, "plan.txt", b"one\n", b"two\n");
    let compared = b.compare_conflict(&group.id, &copy_of(&group)).unwrap();
    let kept = b
        .keep_conflict_version(&group.id, &copy_of(&group), Some(&shown(&group, &compared)))
        .unwrap();
    assert!(matches!(kept, ApiResult::Ok(_)), "{kept:?}");
    world.settle(&mut [&mut a, &mut b]);
    assert!(b.list_conflicts().is_empty());
    assert_eq!(
        world
            .disk("mem:/b/Docs")
            .read_all(&p(&["plan.txt"]))
            .unwrap(),
        b"two\n"
    );
}

// Security review N1: a version that changed on the disk after the comparison showed it is not
// kept blind; nothing is written or deleted.
#[test]
fn a_version_changed_since_it_was_shown_is_not_kept() {
    let world = World::new();
    let (_a, mut b, group) = conflict(&world, "plan.txt", b"one\n", b"two\n");
    let disk = world.disk("mem:/b/Docs");
    let compared = b.compare_conflict(&group.id, &copy_of(&group)).unwrap();
    let seen = shown(&group, &compared);

    // The copy changed: keeping it, or keeping the original and deleting it, is refused.
    assert!(disk.user_write(&p(&[copy_name(&group).as_str()]), b"two, edited\n"));
    for version in [copy_of(&group), original_of(&group)] {
        assert_eq!(
            b.keep_conflict_version(&group.id, &version, Some(&seen))
                .unwrap(),
            ApiResult::Err(KeepRefused::Changed),
            "{version}"
        );
    }
    assert_eq!(disk.read_all(&p(&["plan.txt"])).unwrap(), b"one\n");
    assert!(disk.read_all(&p(&[copy_name(&group).as_str()])).is_some());

    // The original changed.
    assert!(disk.user_write(&p(&[copy_name(&group).as_str()]), b"two\n"));
    assert!(disk.user_write(&p(&["plan.txt"]), b"one, edited\n"));
    assert_eq!(
        b.keep_conflict_version(&group.id, &copy_of(&group), Some(&seen))
            .unwrap(),
        ApiResult::Err(KeepRefused::Changed)
    );
    assert_eq!(disk.read_all(&p(&["plan.txt"])).unwrap(), b"one, edited\n");

    // A stamp that is no stamp, or a third item as the choice, is a wrong request.
    let mut bad = seen.clone();
    if let Some(compared) = bad.compared.as_mut() {
        compared.original = "zz".into();
    }
    assert!(matches!(
        b.keep_conflict_version(&group.id, &copy_of(&group), Some(&bad)),
        Err(SyncError::Invalid(_))
    ));
}

// Keeping the original deletes only the copies the window listed; one added since stays in the
// group.
#[test]
fn keeping_the_original_deletes_only_the_listed_copies() {
    let world = World::new();
    let (mut a, mut b, group) = conflict(&world, "plan.txt", b"one\n", b"two\n");
    let compared = b.compare_conflict(&group.id, &copy_of(&group)).unwrap();
    let seen = shown(&group, &compared);
    // Another round of edits at the same time adds a second copy to the group.
    world.write("mem:/a/Docs", &["plan.txt"], b"three\n");
    world.write("mem:/b/Docs", &["plan.txt"], b"four\n");
    a.tick();
    b.tick();
    world.settle(&mut [&mut a, &mut b]);
    let now = b.list_conflicts();
    assert_eq!(now.len(), 1, "{now:?}");
    assert_eq!(now[0].versions.len(), 3, "{now:?}");
    let added: Vec<_> = now[0]
        .versions
        .iter()
        .filter(|v| !v.original && v.id != copy_of(&group))
        .map(|v| v.id.clone())
        .collect();
    assert_eq!(added.len(), 1);

    // The original was shown before it changed: refused.
    assert_eq!(
        b.keep_conflict_version(&group.id, &original_of(&group), Some(&seen))
            .unwrap(),
        ApiResult::Err(KeepRefused::Changed)
    );
    // Compared again, the window still lists only the copies it knew.
    let compared = b.compare_conflict(&group.id, &copy_of(&group)).unwrap();
    let seen = shown(&group, &compared);
    assert!(matches!(
        b.keep_conflict_version(&group.id, &original_of(&group), Some(&seen))
            .unwrap(),
        ApiResult::Ok(_)
    ));
    world.settle(&mut [&mut a, &mut b]);
    let left = b.list_conflicts();
    assert_eq!(left.len(), 1, "{left:?}");
    let ids: Vec<_> = left[0].versions.iter().map(|v| v.id.clone()).collect();
    assert_eq!(ids.len(), 2, "{left:?}");
    assert!(ids.contains(&added[0]) && !ids.contains(&copy_of(&group)));
}

// "Keep this" names the original or one of the group's own copies, never another item: a stale
// ID from another group would copy that file over the original.
#[test]
fn a_copy_of_another_group_is_never_kept() {
    let world = World::new();
    let (mut a, mut b, first) = conflict(&world, "plan.txt", b"one\n", b"two\n");
    world.write("mem:/a/Docs", &["list.txt"], b"start");
    a.tick();
    world.settle(&mut [&mut a, &mut b]);
    world.write("mem:/a/Docs", &["list.txt"], b"apples\n");
    world.write("mem:/b/Docs", &["list.txt"], b"pears\n");
    a.tick();
    b.tick();
    world.settle(&mut [&mut a, &mut b]);
    let groups = b.list_conflicts();
    assert_eq!(groups.len(), 2, "{groups:?}");
    let second = groups.iter().find(|g| g.id != first.id).unwrap();

    for version in [copy_of(second), original_of(second)] {
        let error = b
            .keep_conflict_version(&first.id, &version, None)
            .unwrap_err();
        assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");
    }
    assert_eq!(
        world
            .disk("mem:/b/Docs")
            .read_all(&p(&["plan.txt"]))
            .unwrap(),
        b"one\n"
    );
    assert_eq!(b.list_conflicts().len(), 2);
}

// Security review R2: the write over the original expects the very file whose stamp was read. A
// change in between (made here by the file system's call hook, without a race) is refused.
#[test]
fn an_original_changed_after_its_stamp_is_not_overwritten() {
    let world = World::new();
    let (_a, mut b, group) = conflict(&world, "plan.txt", b"one\n", b"two\n");
    let disk = world.disk("mem:/b/Docs");
    let compared = b.compare_conflict(&group.id, &copy_of(&group)).unwrap();
    let seen = shown(&group, &compared);
    // The stamps open and look at the original and the copy (four metadata calls); the next
    // call comes after both checks and before the write.
    let mut stats = 0;
    let target = p(&["plan.txt"]);
    disk.set_call_hook(Some(Box::new(move |fs: &MemFs, call| {
        if call == FsCall::Stat {
            stats += 1;
            if stats == 5 {
                assert!(fs.user_write(&target, b"one, edited at the last moment\n"));
            }
        }
    })));
    let kept = b
        .keep_conflict_version(&group.id, &copy_of(&group), Some(&seen))
        .unwrap();
    disk.set_call_hook(None);
    assert_eq!(kept, ApiResult::Err(KeepRefused::Changed));
    assert_eq!(
        disk.read_all(&p(&["plan.txt"])).unwrap(),
        b"one, edited at the last moment\n"
    );
    assert!(disk.read_all(&p(&[copy_name(&group).as_str()])).is_some());
}

/// A conflict whose group gained a second copy after the list was shown: A, B, the group as
/// first listed and as listed now.
fn a_copy_added_later(world: &World) -> (EngineCore, EngineCore, ConflictGroup, ConflictGroup) {
    let (mut a, mut b, group) = conflict(world, "plan.txt", b"one\n", b"two\n");
    world.write("mem:/a/Docs", &["plan.txt"], b"three\n");
    world.write("mem:/b/Docs", &["plan.txt"], b"four\n");
    a.tick();
    b.tick();
    world.settle(&mut [&mut a, &mut b]);
    let mut now = b.list_conflicts();
    assert_eq!(now.len(), 1, "{now:?}");
    let now = now.remove(0);
    assert_eq!(now.versions.len(), 3, "{now:?}");
    (a, b, group, now)
}

// H1: "Keep this one" in the list deletes only the copies the list showed, too.
#[test]
fn the_list_deletes_only_the_copies_it_showed() {
    let world = World::new();
    let (mut a, mut b, before, _now) = a_copy_added_later(&world);
    let added = b.list_conflicts()[0]
        .versions
        .iter()
        .find(|v| !v.original && v.id != copy_of(&before))
        .unwrap()
        .id
        .clone();
    // A copy the list did not show cannot be chosen from it.
    let error = b
        .keep_conflict_version(&before.id, &added, Some(&listed(&before)))
        .unwrap_err();
    assert!(matches!(error, SyncError::Invalid(_)), "{error:?}");

    let kept = b
        .keep_conflict_version(&before.id, &original_of(&before), Some(&listed(&before)))
        .unwrap();
    assert!(matches!(kept, ApiResult::Ok(_)), "{kept:?}");
    world.settle(&mut [&mut a, &mut b]);
    let left = b.list_conflicts();
    assert_eq!(left.len(), 1, "{left:?}");
    let ids: Vec<_> = left[0].versions.iter().map(|v| v.id.clone()).collect();
    assert!(
        ids.contains(&added) && !ids.contains(&copy_of(&before)),
        "{left:?}"
    );
}

// H1: once the original holds the kept content, a copy that cannot be deleted stays in the group
// and the undo still comes back, so nothing looks lost and the change can be taken back. With no
// change at all, the error is the answer.
#[test]
fn a_copy_that_cannot_be_deleted_keeps_the_undo() {
    let world = World::new();
    let (mut a, mut b, _before, now) = a_copy_added_later(&world);
    let disk = world.disk("mem:/b/Docs");
    let before_keep = disk.read_all(&p(&["plan.txt"])).unwrap();
    let copies: Vec<_> = now.versions.iter().filter(|v| !v.original).collect();
    let (chosen, stuck) = (copies[0], copies[1]);
    let chosen_content = disk.read_all(&p(&[chosen.name.as_str()])).unwrap();
    disk.set_locked(&p(&[stuck.name.as_str()]), true);

    let ApiResult::Ok(token) = b
        .keep_conflict_version(&now.id, &chosen.id, Some(&listed(&now)))
        .unwrap()
    else {
        panic!("kept");
    };
    assert!(!token.is_empty(), "the undo comes back");
    assert_eq!(disk.read_all(&p(&["plan.txt"])).unwrap(), chosen_content);
    assert!(disk.read_all(&p(&[chosen.name.as_str()])).is_none());
    assert!(disk.read_all(&p(&[stuck.name.as_str()])).is_some());
    world.settle(&mut [&mut a, &mut b]);
    let left = b.list_conflicts();
    assert_eq!(left.len(), 1, "the copy still waits in the list: {left:?}");
    assert!(left[0].versions.iter().any(|v| v.id == stuck.id));

    b.undo(&token).unwrap();
    world.settle(&mut [&mut a, &mut b]);
    assert_eq!(disk.read_all(&p(&["plan.txt"])).unwrap(), before_keep);

    // Keeping the original changes nothing while its only remaining copy is locked: the error.
    let group = b.list_conflicts().remove(0);
    let locked: Vec<_> = group
        .versions
        .iter()
        .filter(|v| !v.original)
        .map(|v| v.name.clone())
        .collect();
    for name in &locked {
        disk.set_locked(&p(&[name.as_str()]), true);
    }
    let error = b
        .keep_conflict_version(&group.id, &original_of(&group), Some(&listed(&group)))
        .unwrap_err();
    assert!(matches!(error, SyncError::Fs(FsError::Locked)), "{error:?}");
}
