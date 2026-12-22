//! Planning a round, and other whole-tree work, off the engine thread (ADR 0001, amendment
//! "large folders planned in steps").
//!
//! The plan of a round ([`crate::planner::plan`]) is a pure function of the three trees and a
//! few small sets, but it walks every item several times: about 0.65 s for a first sync of
//! 184,000 files, during which the engine thread answered no command
//! (`docs/wiki/raw/2026-12-03-stepwise-planning-measurement.md`). A [`PlanJob`] runs it on a
//! thread of its own on owned copies of its inputs ([`PlanRequest`]), so the engine thread
//! answers commands meanwhile and takes the result in a later round. The folder keys a job by
//! the trees and the server's head it was made from, and drops it when any of them changed
//! (`FolderSync::plan_in_steps`): a plan is never taken from inputs that are no longer the
//! folder's. The job holds nothing of the engine's but its copies, so dropping it only lets the
//! thread finish and its result go; the folder's [`JobLane`] of each kind of work lets one of
//! its threads work at a time, so dropped jobs never pile up threads and copies.
//!
//! New item IDs (conflict copies, kind changes, kept local work) come from [`SeededIds`]: a seed
//! the engine draws from its generator, stretched by SHA-256. The plan thus depends only on its
//! request, and a plan run on the thread equals [`run`] on the engine thread with the same
//! request.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use hangar_drive_protocol::ids::ItemId;
use sha2::{Digest, Sha256};

use crate::exclusions::Excluded;
use crate::merge::{ItemIds, KnownIds, MergeLabels};
use crate::names::LabelWords;
use crate::planner::{plan, Plan, PlanInput};
use crate::tree::{Tree, ROOT};

const ID_LABEL: &[u8] = b"hangar-drive/v1/plan-item-ids";

/// New item IDs from a seed: the first 16 bytes of SHA-256 over a label, the seed and a counter,
/// never [`ROOT`]. With a seed from the device's generator the IDs are as unpredictable and as
/// unlikely to collide as drawn ones; with one seed they are always the same, so a plan run
/// twice from one request gives one result.
#[derive(Debug, Clone)]
pub struct SeededIds {
    seed: [u8; 32],
    counter: u64,
}

impl SeededIds {
    /// IDs stretched from `seed`.
    pub fn new(seed: [u8; 32]) -> Self {
        Self { seed, counter: 0 }
    }
}

impl ItemIds for SeededIds {
    fn new_item_id(&mut self) -> ItemId {
        loop {
            self.counter = self.counter.wrapping_add(1);
            let mut hash = Sha256::new();
            hash.update(ID_LABEL);
            hash.update(self.seed);
            hash.update(self.counter.to_be_bytes());
            let digest: [u8; 32] = hash.finalize().into();
            let mut bytes = [0u8; 16];
            bytes.copy_from_slice(&digest[..16]);
            let id = ItemId::from_bytes(bytes);
            if id != ROOT {
                return id;
            }
        }
    }
}

/// Everything a plan reads, owned, so it can be planned on another thread.
#[derive(Debug, Clone)]
pub struct PlanRequest {
    /// The tree of the verified server head.
    pub remote: Tree,
    /// The merge base.
    pub synced: Tree,
    /// The disk.
    pub local: Tree,
    /// Local deletes not propagated yet ([`PlanInput::delayed`]).
    pub delayed: BTreeSet<ItemId>,
    /// Local deletes the person undid ([`PlanInput::restore`]).
    pub restore: BTreeSet<ItemId>,
    /// The places this device leaves out ([`PlanInput::excluded`]).
    pub excluded: Excluded,
    /// Local changes held back ([`PlanInput::suspended`]).
    pub suspended: BTreeSet<ItemId>,
    /// The words of the conflict copy labels.
    pub words: LabelWords,
    /// The merging device's name.
    pub device: String,
    /// Its local date, `YYYY-MM-DD`.
    pub date: String,
    /// The seed of the new item IDs ([`SeededIds`]).
    pub seed: [u8; 32],
    /// The IDs an earlier try of the same publish gave local items ([`KnownIds`]).
    pub known_ids: BTreeMap<ItemId, ItemId>,
    /// The most items and the deepest item a folder may hold, for [`PlanOutcome::within`].
    pub max_items: usize,
    /// See [`Self::max_items`].
    pub max_depth: usize,
}

/// A plan and what the engine checks of it before it encodes the target.
#[derive(Debug, Clone)]
pub struct PlanOutcome {
    /// The plan.
    pub plan: Plan,
    /// Whether the target is within the limits of a folder ([`Tree::within`]).
    pub within: bool,
}

/// Plans `request` on the calling thread.
pub fn run(request: &PlanRequest) -> PlanOutcome {
    let labels = MergeLabels {
        words: &request.words,
        device: &request.device,
        date: &request.date,
    };
    let plan = plan(
        PlanInput {
            remote: &request.remote,
            synced: &request.synced,
            local: &request.local,
            delayed: &request.delayed,
            restore: &request.restore,
            excluded: &request.excluded,
            suspended: &request.suspended,
        },
        &labels,
        &mut KnownIds::new(&mut SeededIds::new(request.seed), request.known_ids.clone()),
    );
    let within = plan.merged.within(request.max_items, request.max_depth);
    PlanOutcome { plan, within }
}

/// Where a [`Job`] is.
#[derive(Debug)]
pub enum JobState<T> {
    /// The result is made.
    Ready(Box<T>),
    /// Still at work.
    Running,
    /// The thread ended without a result (it panicked).
    Failed,
}

/// Holds the threads of jobs until it is opened, for tests that need a job still at work when
/// the engine thread looks at it. Open unless made with `JobGate::closed`, which exists only in
/// tests and with the `test-support` feature: a build of the app has no gate that can close.
#[derive(Debug, Clone, Default)]
pub struct JobGate {
    closed: Option<std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>>,
}

impl JobGate {
    /// A gate that holds every job started with it until [`Self::open`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn closed() -> Self {
        Self {
            closed: Some(std::sync::Arc::new((
                std::sync::Mutex::new(true),
                std::sync::Condvar::new(),
            ))),
        }
    }

    /// Lets the jobs held and every later one go.
    #[cfg(any(test, feature = "test-support"))]
    pub fn open(&self) {
        if let Some(gate) = &self.closed {
            if let Ok(mut closed) = gate.0.lock() {
                *closed = false;
            }
            gate.1.notify_all();
        }
    }

    fn pass(&self) {
        if let Some(gate) = &self.closed {
            let Ok(mut closed) = gate.0.lock() else {
                return;
            };
            while *closed {
                closed = match gate.1.wait(closed) {
                    Ok(closed) => closed,
                    Err(_) => return,
                };
            }
        }
    }
}

/// One kind of whole-tree work of one folder (its plans, the identifications of its scans, the
/// new local trees of its scans): at most one thread of a lane works at a time (security review
/// of the stepwise planning, N2). A job the folder dropped while its thread works keeps the lane
/// until the thread is through, since the work itself cannot be stopped part way, and the next
/// job of the lane waits for it before it begins; a job dropped before it began never works and
/// ends at once, which frees its copies of the trees. So a person who changes the folder again
/// and again while a large plan runs leaves one thread at work and one waiting, not a thread
/// with copies of every tree per change.
#[derive(Debug, Clone, Default)]
pub struct JobLane {
    /// Whether a thread of the lane works, and the signal of its end or of a dropped job.
    busy: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl JobLane {
    /// Waits until no thread of the lane works or `dropped` is set; takes the lane in the first
    /// case and returns its turn, which hands the lane on when it goes.
    fn enter(&self, dropped: &AtomicBool) -> Option<Turn<'_>> {
        let (lock, signal) = &*self.busy;
        let mut busy = lock.lock().ok()?;
        loop {
            if dropped.load(Ordering::Acquire) {
                return None;
            }
            if !*busy {
                *busy = true;
                return Some(Turn(self));
            }
            busy = signal.wait(busy).ok()?;
        }
    }

    /// Wakes the jobs that wait for the lane, so a dropped one sees it was dropped.
    fn wake(&self) {
        let (lock, signal) = &*self.busy;
        // Taken so no waiter misses the signal between its look at the flag and its wait.
        drop(lock.lock());
        signal.notify_all();
    }

    /// Whether a thread of the lane works now, for tests.
    pub fn busy(&self) -> bool {
        self.busy.0.lock().map(|b| *b).unwrap_or(false)
    }
}

/// A thread's turn on its [`JobLane`]; ending it, also by a panic, lets the next job go.
struct Turn<'a>(&'a JobLane);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let (lock, signal) = &*self.0.busy;
        if let Ok(mut busy) = lock.lock() {
            *busy = false;
        }
        signal.notify_all();
    }
}

/// A result made on a thread of its own from an owned input: the work of the engine thread that
/// reads a whole tree (the plan of a round, the identification of a scan's items) runs there
/// while the engine thread answers commands, and the engine takes the result in a later round
/// while the inputs are still the folder's. Dropping the job lets a thread at work finish alone
/// and one that has not begun end at once ([`JobLane`]).
pub struct Job<T> {
    result: mpsc::Receiver<Option<Box<T>>>,
    /// Set when the job is dropped, with the lane its thread waits for.
    dropped: Option<(std::sync::Arc<AtomicBool>, JobLane)>,
}

impl<T> std::fmt::Debug for Job<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job").finish_non_exhaustive()
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        if let Some((dropped, lane)) = &self.dropped {
            dropped.store(true, Ordering::Release);
            lane.wake();
        }
    }
}

impl<T: Send + 'static> Job<T> {
    /// Starts `work` on `input` on a new thread named `name`, once `gate` lets it go and no
    /// other thread of `lane` works. Where no thread can be started, the work is done here and
    /// the job is ready at once, so the caller always gets its result.
    pub fn start<I: Send + 'static>(
        name: &str,
        input: I,
        work: fn(I) -> T,
        gate: JobGate,
        lane: &JobLane,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        // The input moves to the thread only if it starts; otherwise it comes back here.
        let shared = std::sync::Arc::new(std::sync::Mutex::new(Some(input)));
        let theirs = std::sync::Arc::clone(&shared);
        let dropped = std::sync::Arc::new(AtomicBool::new(false));
        let (seen, their_lane) = (std::sync::Arc::clone(&dropped), lane.clone());
        let started = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                gate.pass();
                // A job dropped before its turn ends here, and its input with it.
                let Some(_turn) = their_lane.enter(&seen) else {
                    return;
                };
                let input = theirs.lock().ok().and_then(|mut slot| slot.take());
                let outcome = input.and_then(|input| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(input))).ok()
                });
                // The engine may have dropped the job meanwhile; then nobody wants the result.
                let _ = tx.send(outcome.map(Box::new));
            });
        if started.is_err() {
            let (tx, rx) = mpsc::sync_channel(1);
            let input = shared.lock().ok().and_then(|mut slot| slot.take());
            let _ = tx.send(input.map(|input| Box::new(work(input))));
            return Self {
                result: rx,
                dropped: None,
            };
        }
        Self {
            result: rx,
            dropped: Some((dropped, lane.clone())),
        }
    }

    /// A job whose result is `value`, made where it was asked for: the work of a small folder,
    /// which takes less than a thread's start and a wait slice.
    pub fn ready(value: T) -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = tx.send(Some(Box::new(value)));
        Self {
            result: rx,
            dropped: None,
        }
    }

    /// Waits at most `slice` for the result.
    pub fn wait(&self, slice: Duration) -> JobState<T> {
        match self.result.recv_timeout(slice) {
            Ok(Some(outcome)) => JobState::Ready(outcome),
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => JobState::Failed,
            Err(mpsc::RecvTimeoutError::Timeout) => JobState::Running,
        }
    }
}

/// A plan made on a thread of its own ([`run`] on a [`PlanRequest`]).
pub type PlanJob = Job<PlanOutcome>;

impl Job<PlanOutcome> {
    /// Starts planning `request` on a new thread of a lane of its own ([`Job::start`]).
    pub fn spawn(request: PlanRequest) -> Self {
        Self::spawn_behind(request, JobGate::default(), &JobLane::default())
    }

    /// [`Self::spawn`] once `gate` lets it go and no other thread of `lane` works.
    pub fn spawn_behind(request: PlanRequest, gate: JobGate, lane: &JobLane) -> Self {
        Self::start(
            "hangar-drive-plan",
            request,
            |request| run(&request),
            gate,
            lane,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::tests::{file, id};
    use crate::tree::Node;

    /// A base, a server that changed one file and renamed another into a name the disk gave a
    /// new file, and a disk that changed the same file differently: the plan needs new IDs (a
    /// content conflict copy and a collision copy).
    fn request(seed: u8) -> PlanRequest {
        let mut synced = Tree::new();
        synced.insert(id(1), Node::dir(ROOT, "d"));
        synced.insert(id(2), Node::file(id(1), "a", file(2)));
        synced.insert(id(3), Node::file(ROOT, "b", file(3)));
        let mut remote = synced.clone();
        remote.insert(id(2), Node::file(id(1), "a", file(20)));
        remote.insert(id(3), Node::file(ROOT, "c", file(3)));
        let mut local = synced.clone();
        local.insert(id(2), Node::file(id(1), "a", file(21)));
        local.insert(id(4), Node::file(ROOT, "c", file(4)));
        PlanRequest {
            remote,
            synced,
            local,
            delayed: BTreeSet::new(),
            restore: BTreeSet::new(),
            excluded: Excluded::none(),
            suspended: BTreeSet::new(),
            words: LabelWords::default(),
            device: "Laptop".to_owned(),
            date: "2026-12-03".to_owned(),
            seed: [seed; 32],
            known_ids: BTreeMap::new(),
            max_items: 1 << 20,
            max_depth: 512,
        }
    }

    fn same(a: &Plan, b: &Plan) {
        assert_eq!(a.merged, b.merged);
        assert_eq!(a.disk, b.disk);
        assert_eq!(a.rekeys, b.rekeys);
        assert_eq!(a.copies, b.copies);
        assert_eq!(a.local_deletes, b.local_deletes);
        assert_eq!(a.skip, b.skip);
        assert_eq!(a.publish, b.publish);
        assert_eq!(a.dropped_local_moves, b.dropped_local_moves);
    }

    fn finish(job: &PlanJob) -> PlanOutcome {
        loop {
            match job.wait(Duration::from_millis(50)) {
                JobState::Ready(outcome) => return *outcome,
                JobState::Running => {}
                JobState::Failed => panic!("the planning thread failed"),
            }
        }
    }

    /// The plan a job makes on its thread is the plan [`run`] makes here from the same request,
    /// new item IDs included, and that is the planner's plan with the same IDs.
    #[test]
    fn a_plan_made_on_the_thread_equals_the_plan_made_at_once() {
        let outcome = finish(&PlanJob::spawn(request(7)));
        let here = run(&request(7));
        assert_eq!(outcome.plan.copies.len(), 2, "{:?}", outcome.plan.copies);
        same(&outcome.plan, &here.plan);
        assert!(outcome.within && here.within);
        let r = request(7);
        let direct = plan(
            PlanInput {
                remote: &r.remote,
                synced: &r.synced,
                local: &r.local,
                delayed: &r.delayed,
                restore: &r.restore,
                excluded: &r.excluded,
                suspended: &r.suspended,
            },
            &MergeLabels {
                words: &r.words,
                device: &r.device,
                date: &r.date,
            },
            &mut SeededIds::new([7; 32]),
        );
        same(&outcome.plan, &direct);
        // Another seed gives the copies other IDs, and nothing else changes.
        let other = run(&request(8)).plan;
        assert_ne!(other.copies, here.plan.copies);
        assert_eq!(other.copies.len(), here.plan.copies.len());
        // With the IDs of the first plan known, it is the first plan again.
        let mut again = request(8);
        again.known_ids = here.plan.rekeys.iter().map(|r| (r.from, r.to)).collect();
        assert!(!again.known_ids.is_empty());
        same(&run(&again).plan, &here.plan);
    }

    #[test]
    fn seeded_ids_are_distinct_and_never_the_root() {
        let mut ids = SeededIds::new([0; 32]);
        let drawn: Vec<ItemId> = (0..10_000).map(|_| ids.new_item_id()).collect();
        let distinct: BTreeSet<ItemId> = drawn.iter().copied().collect();
        assert_eq!(distinct.len(), 10_000);
        assert!(!distinct.contains(&ROOT));
        // One seed, one sequence; another seed, another one.
        let mut again = SeededIds::new([0; 32]);
        assert_eq!(again.new_item_id(), drawn[0]);
        assert_eq!(again.new_item_id(), drawn[1]);
        assert_ne!(SeededIds::new([1; 32]).new_item_id(), drawn[0]);
    }

    #[test]
    fn a_job_reports_running_until_its_plan_is_made() {
        // Held at the gate, the thread cannot have made the plan yet.
        let gate = JobGate::closed();
        let job = PlanJob::spawn_behind(request(1), gate.clone(), &JobLane::default());
        for _ in 0..3 {
            assert!(matches!(
                job.wait(Duration::from_millis(5)),
                JobState::Running
            ));
        }
        gate.open();
        let outcome = finish(&job);
        same(&outcome.plan, &run(&request(1)).plan);
    }

    #[test]
    fn a_dropped_job_lets_its_thread_finish_alone() {
        let job = PlanJob::spawn(request(2));
        drop(job);
        // Nothing to wait for: the thread's send finds no receiver and it ends. A new job runs.
        let outcome = finish(&PlanJob::spawn(request(2)));
        assert!(outcome.plan.publish);
    }

    /// What test jobs share: how many work at once, the most that ever did, how many worked,
    /// and whether they may end (a held job works until the test lets it go, so no assertion
    /// depends on how long a thread happens to run).
    #[derive(Clone, Default)]
    struct Counters {
        now: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        most: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        worked: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        held: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    /// The work of a test job: a while, counted, and as long as the test holds it.
    fn counted(c: Counters) -> usize {
        use std::sync::atomic::Ordering::SeqCst;
        let now = c.now.fetch_add(1, SeqCst) + 1;
        c.most.fetch_max(now, SeqCst);
        c.worked.fetch_add(1, SeqCst);
        std::thread::sleep(Duration::from_millis(40));
        while c.held.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        c.now.fetch_sub(1, SeqCst);
        now
    }

    fn result<T: Send + 'static>(job: &Job<T>) -> T {
        loop {
            match job.wait(Duration::from_millis(50)) {
                JobState::Ready(value) => return *value,
                JobState::Running => {}
                JobState::Failed => panic!("the job's thread failed"),
            }
        }
    }

    /// A job dropped while its thread works keeps its lane until the thread is through: the
    /// next job of the lane waits for it, so one thread of a lane works at a time (security
    /// review of the stepwise planning, N2).
    #[test]
    fn a_dropped_job_keeps_its_lane_until_its_thread_is_through() {
        use std::sync::atomic::Ordering::SeqCst;
        let lane = JobLane::default();
        let c = Counters::default();
        c.held.store(true, SeqCst);
        let first = Job::start("test-job", c.clone(), counted, JobGate::default(), &lane);
        while c.worked.load(SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(first);
        assert!(lane.busy(), "the dropped job's thread still works");
        let second = Job::start("test-job", c.clone(), counted, JobGate::default(), &lane);
        // The second job waits for the lane while the first still works.
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(c.worked.load(SeqCst), 1, "the second job did not wait");
        c.held.store(false, SeqCst);
        assert_eq!(result(&second), 1, "it worked alone");
        assert_eq!(c.most.load(SeqCst), 1);
        assert_eq!(c.worked.load(SeqCst), 2);
    }

    /// A job dropped before its thread began never works: its thread ends at its turn and lets
    /// its input go, and the next job of the lane works.
    #[test]
    fn a_job_dropped_before_it_began_never_works() {
        use std::sync::atomic::Ordering::SeqCst;
        let lane = JobLane::default();
        let gate = JobGate::closed();
        let c = Counters::default();
        let first = Job::start("test-job", c.clone(), counted, gate.clone(), &lane);
        drop(first);
        let second = Job::start("test-job", c.clone(), counted, gate.clone(), &lane);
        gate.open();
        assert_eq!(result(&second), 1);
        // Time for a thread that would work after all to be counted.
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(c.worked.load(SeqCst), 1, "the dropped job worked");
        assert!(!lane.busy());
    }
}
