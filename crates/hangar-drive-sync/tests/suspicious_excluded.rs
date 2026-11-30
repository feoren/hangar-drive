//! The guard for changes that look encrypted (ADR 0001, amendment "suspicious local changes")
//! next to a directory this device excludes (amendment "generated directories excluded per
//! device"). Both rules keep a change of this disk off the server, so they never contradict
//! each other; what has to hold is that an exclusion ends the hold of the files below it: the
//! plan carries the server's version there and never touches the disk, so a record of such a
//! file holds nothing, and it must not count towards the threshold that stops the folder.
//!
//! The "encrypted" content is a fixed pseudo random byte stream, nothing else.

use hangar_drive_protocol::ids::{AccountId, DeviceId, FolderId, InviteToken};
use hangar_drive_sync::account::Account;
use hangar_drive_sync::api::GeneratedAnswer;
use hangar_drive_sync::folder::{
    Ctx, FolderSettings, FolderState, FolderSync, RoundReport, SUSPICIOUS_THRESHOLD,
};
use hangar_drive_sync::memory::{
    ManualClock, MemFs, MemKeychain, MemServer, MemStore, SeededRandom,
};
use hangar_drive_sync::ports::Clock;
use hangar_drive_sync::tree::Node;

const ACCOUNT: AccountId = AccountId::from_bytes([0xac; 16]);
const FOLDER: FolderId = FolderId::from_bytes([0xf0; 16]);

struct Dev {
    fs: MemFs,
    store: MemStore,
    keys: MemKeychain,
    server: MemServer,
    rng: SeededRandom,
    account: Account,
    folder: FolderSync,
    clock: ManualClock,
    settings: FolderSettings,
}

impl Dev {
    fn new() -> Dev {
        let shared = MemServer::new_shared();
        let id = DeviceId::from_bytes([1; 16]);
        let mut server = MemServer::connect(&shared, id);
        let (mut store, mut keys, mut rng) = (
            MemStore::new(),
            MemKeychain::default(),
            SeededRandom::new(1),
        );
        let mut account = Account::create(
            &mut server,
            &mut keys,
            &mut store,
            &mut rng,
            0,
            InviteToken::from_bytes([9; 16]),
            ACCOUNT,
            id,
            "A",
            None,
        )
        .unwrap();
        account
            .create_folder(&mut server, &mut store, FOLDER, "Docs", &mut rng)
            .unwrap();
        let folder = FolderSync::new(&account, FOLDER, "Docs");
        let fs = MemFs::new(true);
        folder.write_marker(&fs).unwrap();
        Dev {
            fs,
            store,
            keys,
            server,
            rng,
            account,
            folder,
            clock: ManualClock::at(1_795_651_200_000),
            settings: FolderSettings::default(),
        }
    }

    fn round(&mut self) -> RoundReport {
        self.folder.request_full_scan();
        self.account
            .refresh(&mut self.server, &mut self.keys, &mut self.store)
            .unwrap();
        let mut cx = Ctx {
            account: &mut self.account,
            server: &mut self.server,
            keychain: &mut self.keys,
            fs: &self.fs,
            store: &mut self.store,
            clock: &self.clock,
            entropy: &mut self.rng,
            settings: &self.settings,
        };
        self.folder.round(&mut cx).unwrap()
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            self.round();
        }
    }

    /// Excludes every open finding.
    fn exclude_all(&mut self) -> u64 {
        let keys: Vec<String> = self
            .folder
            .exclusions()
            .open
            .iter()
            .map(|f| f.place.key())
            .collect();
        let now = self.clock.now_ms();
        match self
            .folder
            .answer_generated(&keys, true, now, &mut self.store)
            .unwrap()
        {
            GeneratedAnswer::Done { count } => count,
            GeneratedAnswer::Full => panic!("the list is full"),
        }
    }

    /// What the server holds at `path`.
    fn on_server(&self, path: &[String]) -> Option<Node> {
        let remote = self.folder.remote();
        remote.lookup(path).and_then(|id| remote.get(&id).cloned())
    }
}

fn p(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

fn doc(i: usize) -> String {
    format!("f{i:03}.docx")
}

/// A document's start: a ZIP signature and text.
fn original(i: usize) -> Vec<u8> {
    let mut bytes = b"PK\x03\x04".to_vec();
    bytes.extend(format!("document {i} with some words ").repeat(200).bytes());
    bytes
}

/// Bytes that look random, different per `seed`.
fn noise(seed: usize, len: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ (seed as u64).wrapping_mul(0x2545_F491_4F6C_DD1D);
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

/// The path of document `i` below `web/node_modules/pkg`.
fn module_doc(i: usize) -> Vec<String> {
    p(&["web", "node_modules", "pkg", &doc(i)])
}

/// A synced `web/node_modules/pkg` with documents, and synced documents at the root. The
/// `package.json` comes last, so the directory is a finding the folder synced already and keeps
/// syncing until the answer.
fn synced_project(modules: usize, docs: usize) -> Dev {
    let mut d = Dev::new();
    d.round();
    assert!(d.fs.user_mkdir(&p(&["web"])));
    assert!(d.fs.user_mkdir(&p(&["web", "node_modules"])));
    assert!(d.fs.user_mkdir(&p(&["web", "node_modules", "pkg"])));
    for i in 0..modules {
        assert!(d.fs.user_write(&module_doc(i), &original(i)));
    }
    for i in 0..docs {
        assert!(d.fs.user_write(&p(&[&doc(i)]), &original(100 + i)));
    }
    d.settle();
    assert!(d.on_server(&module_doc(0)).is_some());
    assert!(d.folder.exclusions().open.is_empty());
    assert!(d
        .fs
        .user_write(&p(&["web", "package.json"]), b"{\"name\":\"web\"}"));
    d.settle();
    let open = &d.folder.exclusions().open;
    assert_eq!(open.len(), 1);
    assert!(!open[0].held, "a synced directory keeps syncing");
    d
}

#[test]
fn excluding_a_directory_ends_the_hold_of_the_files_below_it() {
    let below = SUSPICIOUS_THRESHOLD - 1;
    let mut d = synced_project(below, 2);
    let before: Vec<Option<Node>> = (0..below).map(|i| d.on_server(&module_doc(i))).collect();
    // The files below the finding look encrypted: each is held on its own, the folder syncs on.
    for i in 0..below {
        assert!(d.fs.user_write(&module_doc(i), &noise(i, 8192)));
    }
    d.round();
    assert_eq!(d.folder.state(), FolderState::Active);
    assert_eq!(d.folder.suspicious_files(), below);
    // The person excludes the directory: what it holds here is no change of this device any
    // more, and its files are held no longer.
    assert_eq!(d.exclude_all(), 1);
    d.settle();
    assert_eq!(
        d.folder.suspicious_files(),
        0,
        "no record below the exclusion"
    );
    assert_eq!(d.folder.state(), FolderState::Active);
    // One more file that looks encrypted, outside: held on its own, and the records of the
    // excluded directory do not add up with it to stop the folder.
    assert!(d.fs.user_write(&p(&[&doc(0)]), &noise(500, 8192)));
    d.round();
    assert_eq!(d.folder.suspicious_files(), 1);
    assert_eq!(d.folder.state(), FolderState::Active, "the folder syncs on");
    // Nothing encrypted reached the server, below the exclusion or outside it, and the disk
    // keeps what it holds.
    for (i, was) in before.iter().enumerate() {
        assert_eq!(&d.on_server(&module_doc(i)), was, "{}", doc(i));
        assert_eq!(
            d.fs.read_all(&module_doc(i)).as_deref(),
            Some(noise(i, 8192).as_slice())
        );
    }
    let root = d
        .on_server(&p(&[&doc(0)]))
        .and_then(|n| n.kind.file().copied());
    assert!(root.is_some_and(|v| v.size == original(100).len() as u64));
}

#[test]
fn files_below_an_excluded_directory_are_never_judged() {
    let mut d = synced_project(SUSPICIOUS_THRESHOLD + 5, 0);
    assert_eq!(d.exclude_all(), 1);
    d.settle();
    let before: Vec<Option<Node>> = (0..SUSPICIOUS_THRESHOLD + 5)
        .map(|i| d.on_server(&module_doc(i)))
        .collect();
    // More than the threshold change below the exclusion: this device never reads them.
    for i in 0..SUSPICIOUS_THRESHOLD + 5 {
        assert!(d.fs.user_write(&module_doc(i), &noise(i, 8192)));
    }
    d.settle();
    assert_eq!(d.folder.suspicious_files(), 0);
    assert_eq!(d.folder.state(), FolderState::Active);
    for (i, was) in before.iter().enumerate() {
        assert_eq!(&d.on_server(&module_doc(i)), was, "{}", doc(i));
    }
}

#[test]
fn syncing_an_excluded_directory_again_judges_its_files_anew() {
    let below = SUSPICIOUS_THRESHOLD - 1;
    let mut d = synced_project(below, 0);
    assert_eq!(d.exclude_all(), 1);
    d.settle();
    let before: Vec<Option<Node>> = (0..below).map(|i| d.on_server(&module_doc(i))).collect();
    // While excluded, the files below look encrypted; this device never reads them.
    for i in 0..below {
        assert!(d.fs.user_write(&module_doc(i), &noise(i, 8192)));
    }
    d.settle();
    assert_eq!(d.folder.suspicious_files(), 0);
    // "Sync again": the base forgets the server's items there, so every file on the disk is new
    // and meets the server's version at its place. One that looks encrypted is held, not kept
    // as a conflict copy that would publish it.
    let key = d.folder.exclusions().excluded[0].place.key();
    assert!(d
        .folder
        .include_excluded(&key, &mut d.store)
        .expect("include"));
    d.settle();
    assert_eq!(d.folder.suspicious_files(), below);
    assert_eq!(d.folder.state(), FolderState::Active, "the folder syncs on");
    assert!(d.folder.quiet(), "nothing is tried again every pass");
    let remote = d.folder.remote();
    let pkg = remote
        .lookup(&p(&["web", "node_modules", "pkg"]))
        .expect("the package");
    assert_eq!(remote.children(&pkg).count(), below, "no conflict copy");
    for (i, was) in before.iter().enumerate() {
        assert_eq!(&d.on_server(&module_doc(i)), was, "{}", doc(i));
        assert_eq!(
            d.fs.read_all(&module_doc(i)).as_deref(),
            Some(noise(i, 8192).as_slice())
        );
    }
}
