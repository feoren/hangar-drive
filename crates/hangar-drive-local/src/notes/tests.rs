//! The sequences of ADR 0003, "Implementation steps" (`src-tauri`): a request while the folder is
//! missing, a folder renamed away and back, and another folder at the same path after a grant.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;
use crate::events::EventSink;
use crate::wire::RelPath;

const FOLDER: &str = "00112233445566778899aabbccddeeff";
const OTHER: &str = "ffeeddccbbaa99887766554433221100";

struct World {
    look: Mutex<FolderLook>,
    account: Mutex<AccountState>,
    attached: Mutex<Option<String>>,
    attach_error: Mutex<bool>,
    detached: AtomicUsize,
    existing: Mutex<bool>,
    /// A service whose `grant` is called again from inside `attach` (a second click while the
    /// first is attaching), and what that call returned.
    reenter: Mutex<Option<Arc<NotesService>>>,
    reentered: Mutex<Option<Result<NotesView, NotesError>>>,
    /// How often the folder was looked at.
    looks: AtomicUsize,
}

impl World {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            look: Mutex::new(Self::look_of(FolderState::Ok, None)),
            account: Mutex::new(AccountState::Ready),
            attached: Mutex::new(None),
            attach_error: Mutex::new(false),
            detached: AtomicUsize::new(0),
            existing: Mutex::new(false),
            reenter: Mutex::new(None),
            reentered: Mutex::new(None),
            looks: AtomicUsize::new(0),
        })
    }

    fn look_of(state: FolderState, marker: Option<&str>) -> FolderLook {
        FolderLook {
            state,
            marker: marker.map(str::to_owned),
            path: Some("/home/x/.local/share/com.feoren.hangar/notes".into()),
            refusal: (state == FolderState::Refused).then(|| Refusal {
                kind: RefusalKind::OpenToOthers,
                level: Some("/home/x/.local/share".into()),
            }),
        }
    }

    fn set(&self, state: FolderState, marker: Option<&str>) {
        *lock(&self.look) = Self::look_of(state, marker);
    }
}

impl NotesBackend for World {
    fn look(&self) -> FolderLook {
        self.looks.fetch_add(1, Ordering::SeqCst);
        lock(&self.look).clone()
    }
    fn account(&self) -> AccountState {
        *lock(&self.account)
    }
    fn connection(&self) -> Connection {
        Connection::Online
    }
    fn paused(&self) -> bool {
        false
    }
    fn sync_info(&self) -> Option<SyncInfo> {
        lock(&self.attached).as_ref().map(|_| SyncInfo {
            name: "Hangar Note".into(),
            last_sync_ms: Some(5),
        })
    }
    fn account_has_notes_folder(&self) -> bool {
        *lock(&self.existing)
    }
    fn attach(&self) -> Result<String, AttachError> {
        if *lock(&self.attach_error) {
            return Err(AttachError::ServerAdmitsOldApps);
        }
        let reenter = lock(&self.reenter).take();
        if let Some(service) = reenter {
            *lock(&self.reentered) = Some(service.grant());
        }
        *lock(&self.attached) = Some(FOLDER.into());
        Ok(FOLDER.into())
    }
    fn detach(&self) -> Result<(), String> {
        self.detached.fetch_add(1, Ordering::SeqCst);
        *lock(&self.attached) = None;
        Ok(())
    }
    fn items(&self, items: &[ItemQuery]) -> Result<Vec<ItemState>, NotActive> {
        Ok(items.iter().map(|_| ItemState::Synced).collect())
    }
}

#[derive(Default)]
struct Memory {
    saved: Mutex<Vec<Consent>>,
    fail: Mutex<bool>,
}

impl ConsentStore for Memory {
    fn save(&self, consent: &Consent) -> io::Result<()> {
        if *lock(&self.fail) {
            return Err(io::Error::other("disk full"));
        }
        lock(&self.saved).push(consent.clone());
        Ok(())
    }
}

#[derive(Default)]
struct Sink {
    statuses: AtomicUsize,
}

impl EventSink for Sink {
    fn status_changed(&self) {
        self.statuses.fetch_add(1, Ordering::SeqCst);
    }
    fn items_changed(&self, _paths: &[RelPath]) {}
    fn everything_changed(&self) {}
}

fn service(world: &Arc<World>, consent: Consent) -> (NotesService, Arc<Memory>, Arc<Sink>) {
    let store = Arc::new(Memory::default());
    // No reuse of a look: the tests change the folder and ask at once.
    let service = NotesService::new(world.clone(), store.clone(), consent, || 42)
        .with_look_cache(Duration::ZERO);
    let sink = Arc::new(Sink::default());
    service.set_sink(Some(sink.clone()));
    service.refresh();
    (service, store, sink)
}

fn query() -> ItemQuery {
    ItemQuery {
        path: RelPath::new("general/a.md").unwrap(),
        sha256: [0; 32],
    }
}

fn request(service: &NotesService) -> OutsideState {
    service.request_folder(FolderProfile::HangarNote1)
}

#[test]
fn a_request_while_the_folder_is_missing_then_the_folder_appears_gives_requested_and_a_card() {
    let world = World::new();
    world.set(FolderState::Missing, None);
    let (service, store, sink) = service(&world, Consent::None);
    assert_eq!(
        request(&service),
        OutsideState::WaitingForFolder(crate::state::FolderReason::Missing)
    );
    assert!(service.view().card.is_none(), "nothing is shown yet");
    // The folder appears.
    world.set(FolderState::Ok, None);
    let view = service.view();
    assert_eq!(view.outside, OutsideState::Requested);
    assert!(view.card.is_some());
    assert_eq!(service.status().notes, OutsideState::Requested);
    assert_eq!(service.items_status(&[query()]), Err(NotActive));
    // Never `active`, and only the request was stored.
    assert_eq!(*lock(&store.saved), vec![Consent::Requested]);
    service.refresh();
    assert!(
        sink.statuses.load(Ordering::SeqCst) >= 1,
        "Hangar Note hears of it"
    );
}

#[test]
fn a_notes_folder_renamed_away_and_back_before_consent_changes_nothing() {
    for consent in [Consent::None, Consent::Requested, Consent::Declined] {
        let world = World::new();
        let (service, store, _) = service(&world, consent.clone());
        let before = service.view();
        world.set(FolderState::Missing, None);
        world.set(FolderState::Ok, Some(OTHER));
        let after = service.view();
        assert_eq!(after.outside, before.outside, "{consent:?}");
        assert_eq!(after.consent, before.consent, "{consent:?}");
        assert!(!service.status().notes.is_active());
        assert_eq!(service.items_status(&[query()]), Err(NotActive));
        assert!(lock(&store.saved).is_empty(), "nothing is stored");
    }
}

#[test]
fn after_a_grant_another_folder_at_the_same_path_stops_as_missing() {
    let world = World::new();
    let (service, store, _) = service(&world, Consent::Requested);
    world.set(FolderState::Ok, None);
    let view = service.grant().unwrap();
    assert_eq!(view.consent, ConsentView::Granted);
    assert_eq!(
        lock(&store.saved).last(),
        Some(&Consent::Granted(Grant {
            at_ms: 42,
            profile: 1,
            folder: FOLDER.into()
        }))
    );
    // The folder that was granted: active.
    world.set(FolderState::Ok, Some(FOLDER));
    assert!(service.status().notes.is_active());
    assert_eq!(service.items_status(&[query()]).unwrap().len(), 1);
    // Another folder of the same path (a marker of another account folder, or none).
    for marker in [Some(OTHER), None] {
        world.set(FolderState::Ok, marker);
        assert_eq!(
            service.status().notes,
            OutsideState::Unavailable(crate::state::FolderReason::Missing),
            "{marker:?}"
        );
        assert_eq!(service.items_status(&[query()]), Err(NotActive));
    }
}

#[test]
fn a_grant_needs_the_card_the_folder_and_a_working_attach() {
    let world = World::new();
    let (svc, store, _) = service(&world, Consent::None);
    assert!(matches!(
        svc.grant(),
        Err(NotesError::Refused(Refused::NotRequested))
    ));
    assert!(lock(&world.attached).is_none(), "nothing was attached");
    request(&svc);
    world.set(FolderState::Refused, None);
    assert!(matches!(
        svc.grant(),
        Err(NotesError::Refused(Refused::FolderNotOk))
    ));
    world.set(FolderState::Ok, None);
    *lock(&world.attach_error) = true;
    assert!(matches!(svc.grant(), Err(NotesError::Attach(_))));
    assert_eq!(svc.view().consent, ConsentView::Requested);
    *lock(&world.attach_error) = false;
    // A store that fails leaves the consent and detaches what was attached.
    *lock(&store.fail) = true;
    assert!(matches!(svc.grant(), Err(NotesError::Store(_))));
    assert_eq!(svc.view().consent, ConsentView::Requested);
    assert_eq!(world.detached.load(Ordering::SeqCst), 1);
    assert!(lock(&world.attached).is_none());
}

#[test]
fn decline_end_and_enable_follow_the_table_and_a_declined_request_stays_quiet() {
    let world = World::new();
    let (svc, _, _) = service(&world, Consent::None);
    request(&svc);
    assert_eq!(svc.decline().unwrap().consent, ConsentView::Declined);
    assert_eq!(request(&svc), OutsideState::Declined);
    assert!(svc.view().card.is_none());
    assert_eq!(svc.enable().unwrap().consent, ConsentView::Requested);
    assert!(svc.view().card.is_some());
    assert!(svc.end().is_err(), "end needs a grant");
    svc.grant().unwrap();
    assert!(svc.enable().is_err());
    assert_eq!(svc.end().unwrap().consent, ConsentView::Declined);
    assert_eq!(world.detached.load(Ordering::SeqCst), 1);
}

#[test]
fn the_card_waits_for_the_setup_and_names_the_join() {
    let world = World::new();
    *lock(&world.account) = AccountState::NotSetUp;
    let (svc, _, _) = service(&world, Consent::None);
    assert_eq!(request(&svc), OutsideState::Requested);
    assert!(svc.view().card.is_none(), "after setup");
    *lock(&world.account) = AccountState::Ready;
    *lock(&world.existing) = true;
    let card = svc.view().card.unwrap();
    assert!(card.joins_existing);
    assert!(card.path.ends_with("notes"));
}

#[test]
fn a_refusal_names_the_folder_that_caused_it() {
    let world = World::new();
    world.set(FolderState::Refused, None);
    let (svc, _, _) = service(&world, Consent::Requested);
    let refusal = svc.view().refusal.unwrap();
    assert_eq!(refusal.kind, RefusalKind::OpenToOthers);
    assert_eq!(refusal.level.as_deref(), Some("/home/x/.local/share"));
}

#[test]
fn a_request_for_another_profile_changes_nothing() {
    let world = World::new();
    let (svc, store, _) = service(&world, Consent::None);
    assert_eq!(svc.request_folder(FolderProfile::Plain), OutsideState::None);
    assert!(lock(&store.saved).is_empty());
}

#[test]
fn a_second_grant_while_the_first_attaches_changes_nothing_and_detaches_nothing() {
    let world = World::new();
    let store = Arc::new(Memory::default());
    let svc = Arc::new(NotesService::new(
        world.clone(),
        store.clone(),
        Consent::Requested,
        || 42,
    ));
    *lock(&world.reenter) = Some(Arc::clone(&svc));
    let view = svc.grant().unwrap();
    assert_eq!(view.consent, ConsentView::Granted);
    assert!(matches!(
        lock(&world.reentered).take(),
        Some(Err(NotesError::InProgress))
    ));
    assert_eq!(world.detached.load(Ordering::SeqCst), 0, "nothing detached");
    assert!(lock(&world.attached).is_some(), "the folder stays attached");
    assert_eq!(lock(&store.saved).len(), 1, "one grant stored");
    // The cycle service -> world -> service is gone with the `take` above.
}

fn granted() -> Consent {
    Consent::Granted(Grant {
        at_ms: 1,
        profile: 1,
        folder: FOLDER.into(),
    })
}

/// N-4 of the security review: the routes of the local server reuse one look at the folder for a
/// second, however often they are asked; what the person does in the window looks anew.
#[test]
fn the_routes_of_the_server_reuse_one_look_at_the_folder() {
    let world = World::new();
    world.set(FolderState::Ok, Some(FOLDER));
    let store = Arc::new(Memory::default());
    let svc = NotesService::new(world.clone(), store, granted(), || 42)
        .with_look_cache(Duration::from_secs(3600));
    svc.refresh();
    let after_setup = world.looks.load(Ordering::SeqCst);
    for _ in 0..50 {
        let _ = svc.status();
        let _ = svc.request_folder(FolderProfile::HangarNote1);
        let _ = svc.items_status(&[query()]);
    }
    assert_eq!(
        world.looks.load(Ordering::SeqCst),
        after_setup,
        "no new look for 150 requests"
    );
    // The folder goes away: the server's answers keep the look until it expires ...
    world.set(FolderState::Missing, None);
    assert!(svc.status().notes.is_active());
    // ... and the window's view looks anew, which renews the cache.
    assert!(!svc.view().outside.is_active());
    assert!(!svc.status().notes.is_active());
}

#[test]
fn an_expired_look_is_made_again() {
    let world = World::new();
    let store = Arc::new(Memory::default());
    let svc =
        NotesService::new(world.clone(), store, granted(), || 42).with_look_cache(Duration::ZERO);
    svc.refresh();
    let before = world.looks.load(Ordering::SeqCst);
    let _ = svc.status();
    let _ = svc.status();
    assert_eq!(world.looks.load(Ordering::SeqCst), before + 2);
}

/// A folder retired on another device, or stopped through the general commands: consent goes to
/// `declined`, and a folder that still runs is stopped here.
#[test]
fn a_retired_folder_declines_the_consent_and_stops_the_folder() {
    let world = World::new();
    let (svc, store, _) = service(&world, granted());
    *lock(&world.attached) = Some(FOLDER.into());
    svc.retired().unwrap();
    assert_eq!(svc.view().consent, ConsentView::Declined);
    assert_eq!(lock(&store.saved).last(), Some(&Consent::Declined));
    assert_eq!(world.detached.load(Ordering::SeqCst), 1);
    // Without a grant there is nothing to stop and nothing changes.
    let (svc, store, _) = service(&world, Consent::Requested);
    svc.retired().unwrap();
    assert_eq!(svc.view().consent, ConsentView::Requested);
    assert!(lock(&store.saved).is_empty());
    assert_eq!(world.detached.load(Ordering::SeqCst), 1);
}
