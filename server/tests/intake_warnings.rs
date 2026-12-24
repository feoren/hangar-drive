//! What the log tells the operator once a directory could not be flushed (ADR 0001, amendment of
//! 2026-12-24). One test in a file of its own: `tracing` remembers per call site whether anybody
//! listens, so tests without a subscriber in the same process could silence it.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hangar_drive_protocol::ids::{AccountId, FolderId, ObjectId};
use hangar_drive_server::store::{Flush, FsStore, IntakeOptions, ObjectKey, ObjectStore};

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Lines {
    fn take(&self) -> String {
        String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
    }
}

fn install(store: &FsStore, body: &[u8]) -> std::io::Result<()> {
    let staged = store.staging_path().unwrap();
    std::fs::write(&staged, body).unwrap();
    let key = ObjectKey {
        account: AccountId::from_bytes([1; 16]),
        folder: FolderId::from_bytes([2; 16]),
        id: ObjectId::from_bytes([3; 32]),
    };
    store.install(&staged, &key)
}

/// The only line with "operator warning"; it asks for a restart and names `dir`.
fn assert_one_warning(text: &str, dir: &str) {
    let warnings: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("operator warning"))
        .collect();
    assert_eq!(warnings.len(), 1, "{text}");
    assert!(warnings[0].contains("restart the server"), "{text}");
    assert!(warnings[0].contains(dir), "{text}");
}

#[test]
fn a_directory_that_cannot_be_flushed_is_named_once() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/.tmp/server/intake-warnings");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let failing = Arc::new(AtomicBool::new(false));
    let fail = failing.clone();
    let options = IntakeOptions {
        rotate_after: Duration::ZERO,
        settle_after: Duration::ZERO,
        job: false,
        flush_hook: Some(Arc::new(move |what, _: &Path| {
            match what == Flush::Dir && fail.load(Ordering::Relaxed) {
                true => Err(std::io::Error::other("no flush (test)")),
                false => Ok(()),
            }
        })),
        ..IntakeOptions::default()
    };
    let mut store = FsStore::open(root.join("objects"), root.join("staging")).unwrap();
    let dir = root.join("intake");
    let left = FsStore::left_over(&dir).unwrap();
    store
        .start_intake(&dir, left, &HashMap::new(), &[], options)
        .unwrap();
    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    // The direct way. The directories exist by then, so the object's own is the one that fails.
    let large = vec![1; 300 << 10];
    install(&store, &large).unwrap();
    failing.store(true, Ordering::Relaxed);
    for _ in 0..3 {
        install(&store, &large).unwrap_err();
    }
    let folder = "02".repeat(16);
    assert_one_warning(&lines.take(), &folder);

    // The directory of the log: no promise to try again, which would never come true.
    install(&store, b"small").unwrap();
    for _ in 0..3 {
        store.maintain(&AtomicBool::new(false));
    }
    let text = lines.take();
    assert_one_warning(&text, "intake");
    assert!(!text.contains("tried again"), "{text}");
    assert!(text.contains("no further one until the server is restarted"));
}
