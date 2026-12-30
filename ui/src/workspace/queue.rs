//! Copies, moves and deletes run here in the background, two at a time, for every window.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::ensure;

use crate::{
    archives::{
        edit::{self, Change},
        pack::{self, Recipe},
        unpack::{self, Pick, Placed, Shape, Switches, Unpacked},
        Secret,
    },
    phones,
    words::{self, say},
    file_jobs::{self, Conflict, Problem, Progress, Question, Receipt, Transfer, TransferControl},
};

const AT_ONCE: usize = 2;
const FINISHED: usize = 30;
type Choices = HashMap<(PathBuf, PathBuf), (Conflict, Option<String>)>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Copy,
    Move,
    Recycle,
    Extract(Shape),
    /// Reads archives to their end without writing anything.
    Test,
    Pack,
    /// Adds, renames or deletes inside a ZIP.
    Change,
    /// Copies from a phone, which only `phones` can read.
    Import,
}

/// What some kinds of work need to know besides the paths.
pub(super) enum Task {
    Pack(Recipe),
    Change(Change),
    /// Recycles the paths only while they are the same as in this finished archive.
    Originals(Originals),
}

pub(super) struct Originals {
    paths: Vec<PathBuf>,
    print: u64,
    archive: Vec<(PathBuf, file_jobs::Identity)>,
}

impl Kind {
    fn unpacks(self) -> bool {
        matches!(self, Self::Extract(_) | Self::Test)
    }

    /// Writes one archive, which is read again before it counts.
    pub fn packs(self) -> bool {
        matches!(self, Self::Pack | Self::Change)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Phase {
    Waiting,
    Counting,
    Running,
    /// Some names are already taken and the user has to choose.
    Asking,
    Done,
    /// Finished, but some items need attention.
    Problems,
    Canceled,
}

impl Phase {
    pub fn finished(self) -> bool {
        matches!(self, Self::Done | Self::Problems | Self::Canceled)
    }
}

pub(super) struct Request {
    pub reviewed: Option<Arc<file_jobs::Reviewed>>,
    pub destination_identity: Option<file_jobs::Identity>,
    pub kind: Kind,
    pub paths: Vec<PathBuf>,
    pub folder: Option<PathBuf>,
    /// None asks when a name is already taken.
    pub policy: Option<Conflict>,
    pub verify: bool,
    /// Clears a cut from the clipboard after everything moved.
    pub cut: Option<u32>,
    /// A temporary folder that lives as long as the job does.
    pub hold: Option<tempfile::TempDir>,
    /// A password that is already known for these archives.
    pub secret: Secret,
    pub task: Option<Task>,
    /// Only these parts of the archive are unpacked.
    pub pick: Option<Arc<Pick>>,
    /// Something that must outlive the job, such as the copy of an archive that lies in another one.
    pub keep: Option<Arc<dyn std::any::Any + Send + Sync>>,
    pub title: Option<String>,
    pub then: Option<Then>,
}

/// Gets the unpacked files of a job that prepares something, and returns what the user is told.
/// Such files are temporary, so they cannot be undone or shown.
pub(super) type Then = Box<dyn FnOnce(Vec<PathBuf>) -> String + Send>;

impl Request {
    pub fn new(kind: Kind, paths: Vec<PathBuf>, folder: Option<PathBuf>) -> Self {
        Self { reviewed: None, destination_identity: None, kind, paths, folder, policy: None, verify: false, cut: None, hold: None, secret: Secret::default(), task: None, pick: None, keep: None, title: None, then: None }
    }
}

/// What one item of a job still needs.
#[derive(Clone)]
struct Item {
    source: PathBuf,
    /// Retried files from inside a folder go back to that folder, not to the top.
    folder: Option<PathBuf>,
}

pub(super) struct PendingConflict {
    source: PathBuf,
    folder: PathBuf,
    pub shape: i32,
    detail: String,
}

pub(super) struct Job {
    pub id: i32,
    pub kind: Kind,
    pub folder: Option<PathBuf>,
    pub phase: Phase,
    pub title: String,
    pub conflicts: usize,
    pub conflict_details: String,
    pub total: usize,
    pub done: usize,
    pub skipped: usize,
    pub problems: Vec<Problem>,
    pub left: usize,
    pub message: String,
    pub bytes: u64,
    pub speed: f64,
    pub progress: Arc<Progress>,
    pub paused: Arc<AtomicBool>,
    /// The window has shown the result of the last run.
    reported: bool,
    previous_done: usize,
    items: Vec<Item>,
    policy: Option<Conflict>,
    pub verify: bool,
    cut: Option<u32>,
    reviewed: Option<Arc<file_jobs::Reviewed>>,
    destination_identity: Option<file_jobs::Identity>,
    reviewed_conflicts: Option<file_jobs::Reviewed>,
    pub pending_conflicts: VecDeque<PendingConflict>,
    choices: Choices,
    pub conflict_step: i32,
    _hold: Option<tempfile::TempDir>,
    _keep: Option<Arc<dyn std::any::Any + Send + Sync>>,
    pick: Option<Arc<Pick>>,
    then: Option<Then>,
    /// Prepares files for something else instead of keeping them.
    pub passing: bool,
    named: bool,
    /// Unpacked archives that wait for an answer about taken names.
    unpacked: Vec<Unpacked>,
    /// Passwords that were given for this job. They go when it ends.
    secrets: Vec<Secret>,
    task: Option<Task>,
    /// What went into a finished archive. It can go to the Recycle Bin now.
    originals: Option<Originals>,
    /// The archive that this job changes.
    archive: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
    sample: (Instant, u64),
}

impl Job {
    /// Work done and planned, in bytes. Moves on one drive and deletes count items instead.
    pub fn portion(&self) -> f32 {
        if self.phase == Phase::Done {
            return 1.;
        }
        let part = if self.kind == Kind::Recycle && self.phase == Phase::Running {
            // Shell attempts advance the bar while Bin receipts are being verified.
            let processed = self.previous_done + self.problems.len()
                + self.progress.files.load(Ordering::Relaxed) as usize;
            (processed as f64 / self.total.max(1) as f64).min(0.98)
        } else if self.bytes == 0 {
            (self.done + self.skipped + self.problems.len()) as f64 / self.total.max(1) as f64
        } else {
            let work = self.bytes as f64 * if self.verify { 2. } else { 1. };
            self.worked() as f64 / work
        };
        part.clamp(0., 1.) as f32
    }

    fn worked(&self) -> u64 {
        self.progress.copied.load(Ordering::Relaxed) + self.progress.checked.load(Ordering::Relaxed)
    }

    pub fn copied(&self) -> u64 {
        self.progress.copied.load(Ordering::Relaxed).min(self.bytes)
    }

    pub fn seconds_left(&self) -> Option<u64> {
        let work = self.bytes * if self.verify { 2 } else { 1 };
        (self.speed > 1. && work > 0).then(|| (work.saturating_sub(self.worked()) as f64 / self.speed).ceil() as u64)
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// The size of an archive that needs a yes before it is unpacked further.
    pub fn huge(&self) -> Option<u64> {
        match *self.progress.question.lock().unwrap() {
            Question::Huge(bytes) if !self.phase.finished() => Some(bytes),
            _ => None,
        }
    }

    /// The archive that needs a password, and whether the last one was wrong.
    pub fn locked(&self) -> Option<(String, bool)> {
        match &*self.progress.question.lock().unwrap() {
            Question::Password { archive, wrong } if !self.phase.finished() => Some((archive.clone(), *wrong)),
            _ => None,
        }
    }

    pub fn asks(&self) -> bool {
        self.phase == Phase::Asking || self.huge().is_some() || self.locked().is_some()
    }

    pub fn has_originals(&self) -> bool {
        self.originals.is_some()
    }

    pub fn can_retry(&self) -> bool {
        self.phase.finished() && !self.passing && (self.task.is_some() || !self.kind.packs()) && (self.left > 0 || self.problems.iter().any(|problem| problem.retry))
    }
}

/// Called on a worker when a job ends or needs an answer.
pub(super) struct Finished {
    pub id: i32,
    pub message: String,
    /// Folders whose listing may have changed.
    pub folders: Vec<PathBuf>,
    pub arrived: Vec<PathBuf>,
    pub moved: Vec<(PathBuf, PathBuf)>,
    pub receipts: Vec<Receipt>,
    pub recycled: usize,
    pub ended: bool,
}

pub(super) type Report = dyn Fn(Finished) + Send + Sync;

#[derive(Default)]
pub(super) struct Queue {
    jobs: Mutex<Vec<Job>>,
    next: AtomicUsize,
    /// Hidden folders that are being removed right now.
    clearing: Arc<AtomicUsize>,
}

impl Queue {
    /// Large folders take a while to remove, so the window does not wait for it.
    fn discard(&self, unpacked: Vec<Unpacked>) {
        if unpacked.is_empty() {
            return;
        }
        let clearing = self.clearing.clone();
        clearing.fetch_add(1, Ordering::AcqRel);
        std::thread::spawn(move || {
            drop(unpacked);
            clearing.fetch_sub(1, Ordering::AcqRel);
        });
    }

    pub fn read<T>(&self, view: impl FnOnce(&[Job]) -> T) -> T {
        view(&self.jobs.lock().unwrap())
    }

    pub fn working(&self) -> usize {
        self.read(|jobs| {
            jobs.iter()
                .filter(|job| {
                    !job.reported || matches!(job.phase, Phase::Waiting | Phase::Counting | Phase::Running)
                })
                .count()
        })
    }

    pub fn settle(&self, id: i32) {
        self.edit(id, |job| job.reported = true);
        self.trim_finished(id);
    }

    // Receipts have already gone to the separate undo history by settlement.
    // Keep the latest result and prefer retiring older jobs without retry work.
    fn trim_finished(&self, latest: i32) {
        let mut jobs = self.jobs.lock().unwrap();
        let mut retired = Vec::new();
        let settled = |job: &Job| job.reported && job.phase.finished();
        let count = jobs.iter().filter(|job| settled(job)).count();
        for _ in FINISHED..count {
            let eligible = |job: &Job| settled(job) && job.id != latest;
            let index = jobs.iter().position(|job| eligible(job) && !job.can_retry() && !job.has_originals())
                .or_else(|| jobs.iter().position(eligible));
            let Some(index) = index else { break };
            retired.push(jobs.remove(index));
        }
        // Releasing a temporary directory can involve disk I/O.
        drop(jobs);
        drop(retired);
    }

    pub fn folder(&self, id: i32) -> Option<PathBuf> {
        self.edit(id, |job| job.folder.clone().or_else(|| job.problems.first().map(|problem| problem.folder.clone())))
            .flatten()
    }

    /// Stops everything and waits a moment, so no half-made copies stay behind.
    pub fn shut_down(&self) {
        self.cancel_all();
        let limit = Instant::now() + Duration::from_secs(5);
        while Instant::now() < limit
            && (self.clearing.load(Ordering::Acquire) > 0
                || self.read(|jobs| jobs.iter().any(|job| matches!(job.phase, Phase::Counting | Phase::Running))))
        {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn add(self: &Arc<Self>, request: Request, runtime: &tokio::runtime::Handle, report: Arc<Report>) -> i32 {
        let id = self.insert(request);
        self.pump(runtime, &report);
        id
    }

    fn insert(&self, request: Request) -> i32 {
        let id = self.next.fetch_add(1, Ordering::Relaxed) as i32 + 1;
        let items: Vec<_> = request.paths.into_iter().map(|source| Item { source, folder: None }).collect();
        let job = Job {
            id,
            kind: request.kind,
            named: request.title.is_some(),
            title: match (request.title, &request.task) {
                (Some(title), _) => title,
                (None, Some(task)) => task.title(&items),
                (None, None) => title(request.kind, &items, request.folder.as_deref(), request.pick.as_deref()),
            },
            archive: items.first().filter(|_| request.kind == Kind::Change).map(|item| item.source.clone()),
            originals: None,
            task: request.task,
            folder: request.folder,
            phase: Phase::Waiting,
            conflicts: 0,
            conflict_details: String::new(),
            total: items.len(),
            done: 0,
            skipped: 0,
            problems: vec![],
            left: items.len(),
            message: String::new(),
            bytes: 0,
            speed: 0.,
            progress: Arc::default(),
            paused: Arc::default(),
            reported: false,
            previous_done: 0,
            items,
            policy: request.policy,
            verify: request.verify || request.kind.packs(),
            cut: request.cut,
            reviewed: request.reviewed,
            destination_identity: request.destination_identity,
            reviewed_conflicts: None,
            pending_conflicts: Default::default(),
            choices: Default::default(),
            conflict_step: 0,
            _hold: request.hold,
            _keep: request.keep,
            pick: request.pick,
            passing: request.then.is_some(),
            then: request.then,
            unpacked: vec![],
            secrets: Some(request.secret).filter(|secret| !secret.is_empty()).into_iter().collect(),
            cancel: Arc::default(),
            sample: (Instant::now(), 0),
        };
        self.jobs.lock().unwrap().push(job);
        id
    }

    /// Starts waiting jobs while there is room. A paused job gives its place to the next one.
    pub fn pump(self: &Arc<Self>, runtime: &tokio::runtime::Handle, report: &Arc<Report>) {
        let mut jobs = self.jobs.lock().unwrap();
        let mut busy = jobs
            .iter()
            .filter(|job| matches!(job.phase, Phase::Counting | Phase::Running) && !job.is_paused())
            .count();
        // Two changes of one archive follow each other, also while the first one is paused.
        let mut open: Vec<_> =
            jobs.iter().filter(|job| matches!(job.phase, Phase::Counting | Phase::Running)).filter_map(|job| job.archive.clone()).collect();
        for job in jobs.iter_mut().filter(|job| job.phase == Phase::Waiting && !job.is_paused()) {
            if busy >= AT_ONCE {
                break;
            }
            if let Some(archive) = &job.archive {
                if open.contains(archive) {
                    continue;
                }
                open.push(archive.clone());
            }
            busy += 1;
            job.phase = Phase::Counting;
            let (queue, report, handle, id) = (self.clone(), report.clone(), runtime.clone(), job.id);
            runtime.spawn_blocking(move || {
                let finished = queue.run(id);
                report(finished);
                queue.pump(&handle, &report);
            });
        }
    }

    fn edit<T>(&self, id: i32, change: impl FnOnce(&mut Job) -> T) -> Option<T> {
        self.jobs.lock().unwrap().iter_mut().find(|job| job.id == id).map(change)
    }

    /// Lets a job go on that asked about its size.
    pub fn accept(&self, id: i32) {
        self.edit(id, |job| {
            *job.progress.question.lock().unwrap() = Question::Accepted;
            job.paused.store(false, Ordering::Release);
        });
    }

    /// Answers the question about a password. An empty one leaves the locked files out.
    pub fn unlock(&self, id: i32, secret: Secret) {
        self.edit(id, |job| {
            if job.locked().is_none() {
                return;
            }
            *job.progress.answer.lock().unwrap() = Some(secret);
            *job.progress.question.lock().unwrap() = Question::None;
            job.paused.store(false, Ordering::Release);
        });
    }

    pub fn pause(&self, id: i32) {
        self.edit(id, |job| {
            if job.huge().is_some() || job.locked().is_some() {
                return;
            }
            job.paused.fetch_xor(true, Ordering::AcqRel);
            job.speed = 0.;
        });
    }

    pub fn cancel(&self, id: i32) {
        let unpacked = self.edit(id, |job| {
            job.cancel.store(true, Ordering::Release);
            let idle = matches!(job.phase, Phase::Waiting | Phase::Asking);
            if idle {
                job.phase = Phase::Canceled;
                job.secrets.clear();
                job.then = None;
                job.reported = true;
                let ready = !job.unpacked.is_empty();
                job.message = if ready { "Canceled. The extracted files were removed" } else { "Canceled before it started" }.into();
            }
            if idle { std::mem::take(&mut job.unpacked) } else { vec![] }
        });
        self.discard(unpacked.unwrap_or_default());
        self.trim_finished(id);
    }

    pub fn cancel_all(&self) {
        let ids: Vec<_> = self.read(|jobs| jobs.iter().map(|job| job.id).collect());
        for id in ids {
            self.cancel(id);
        }
    }

    pub fn decide(&self, id: i32, policy: Conflict) {
        self.edit(id, |job| {
            if job.phase == Phase::Asking {
                job.policy = Some(policy);
                job.reported = false;
                job.phase = Phase::Waiting;
            }
        });
    }

    pub fn decide_item(&self, id: i32, step: i32, action: i32, name: &str, all: bool) -> Result<(), &'static str> {
        self.edit(id, |job| {
            if job.phase != Phase::Asking || step != job.conflict_step {
                return Ok(());
            }
            let Some(current) = job.pending_conflicts.front() else { return Ok(()) };
            let shape = current.shape;
            let (policy, rename) = match action {
                3 => (Conflict::Skip, None),
                4 => (Conflict::KeepBoth, None),
                5 if shape != 0 => (Conflict::Replace, None),
                6 => {
                    if !crate::archives::valid_filename(name) {
                        return Err("Enter a valid Windows filename");
                    }
                    let name_key = name.to_lowercase();
                    if current.source.file_name().is_some_and(|original| original.to_string_lossy().to_lowercase() == name_key) {
                        return Err("Enter a different name for this item");
                    }
                    if job.choices.iter().any(|((_, folder), (_, planned))| {
                        folder == &current.folder && planned.as_ref().is_some_and(|planned| planned.to_lowercase() == name_key)
                    }) {
                        return Err("This name is already planned for another item");
                    }
                    (Conflict::Skip, Some(name.to_owned()))
                }
                _ => return Ok(()),
            };
            let original = job.pending_conflicts.pop_front().unwrap();
            job.choices.insert((original.source, original.folder), (policy, rename));
            if all && action != 6 {
                job.pending_conflicts.retain(|conflict| {
                    if conflict.shape != shape {
                        return true;
                    }
                    job.choices.insert((conflict.source.clone(), conflict.folder.clone()), (policy, None));
                    false
                });
            }
            job.conflict_step = job.conflict_step.wrapping_add(1);
            job.conflict_details = job.pending_conflicts.front().map_or_else(String::new, |conflict| conflict.detail.clone());
            job.conflicts = job.pending_conflicts.len();
            if job.pending_conflicts.is_empty() {
                job.policy = Some(Conflict::Skip);
                job.reported = false;
                job.phase = Phase::Waiting;
            }
            Ok(())
        }).unwrap_or(Ok(()))
    }

    /// Runs what failed or never started again. Finished items are left alone.
    pub fn retry(&self, id: i32) {
        self.edit(id, |job| {
            if !job.can_retry() {
                return;
            }
            let (again, kept): (Vec<_>, Vec<_>) =
                std::mem::take(&mut job.problems).into_iter().partition(|problem| problem.retry);
            job.problems = kept;
            job.items.extend(again.into_iter().map(|problem| Item {
                source: problem.source,
                folder: (job.kind != Kind::Recycle).then_some(problem.folder),
            }));
            job.left = job.items.len();
            job.previous_done = job.done;
            job.total = job.done + job.skipped + job.problems.len() + job.left;
            job.cancel = Arc::default();
            job.paused = Arc::default();
            job.progress = Arc::default();
            job.sample = (Instant::now(), 0);
            if job.reviewed_conflicts.take().is_some() {
                job.policy = None;
                job.choices.clear();
                job.pending_conflicts.clear();
            }
            job.message.clear();
            job.reported = false;
            job.phase = Phase::Waiting;
        });
    }

    /// Hands over what may be recycled. It is offered only once.
    pub fn originals(&self, id: i32) -> Option<Request> {
        let originals = self.edit(id, |job| job.originals.take()).flatten()?;
        Some(Request { task: Some(Task::Originals(originals)), ..Request::new(Kind::Recycle, vec![], None) }).map(|mut request| {
            if let Some(Task::Originals(originals)) = &request.task {
                request.paths = originals.paths.clone();
            }
            request
        })
    }

    pub fn clear_finished(&self) {
        let mut jobs = self.jobs.lock().unwrap();
        let (keep, retired): (Vec<_>, Vec<_>) = std::mem::take(&mut *jobs)
            .into_iter().partition(|job| !job.phase.finished() || !job.reported);
        *jobs = keep;
        drop(jobs);
        drop(retired);
    }

    /// Measures speed from the bytes since the last call.
    pub fn sample(&self) {
        for job in self.jobs.lock().unwrap().iter_mut() {
            let elapsed = job.sample.0.elapsed();
            if job.phase != Phase::Running || job.is_paused() {
                job.sample = (Instant::now(), job.worked());
            } else if elapsed >= Duration::from_millis(400) {
                let worked = job.worked();
                let now = worked.saturating_sub(job.sample.1) as f64 / elapsed.as_secs_f64();
                job.speed = if job.speed == 0. { now } else { job.speed * 0.7 + now * 0.3 };
                job.sample = (Instant::now(), worked);
            }
        }
    }

    fn run(&self, id: i32) -> Finished {
        let start = self.edit(id, |job| {
            (
                (job.kind, job.folder.clone(), job.policy, job.verify),
                std::mem::take(&mut job.items),
                (job.cancel.clone(), job.paused.clone(), job.progress.clone()),
            )
        });
        let Some(((kind, folder, policy, verify), items, (cancel, paused, progress))) = start else {
            return Finished { id, message: String::new(), folders: vec![], arrived: vec![], moved: vec![], receipts: vec![], recycled: 0, ended: false };
        };
        let problems = Mutex::new(Vec::new());
        let staging = file_jobs::Staging::default();
        let extra_receipts = Mutex::new(Vec::new());
        let control = TransferControl {
            staging: Some(&staging),
            pause: Some(&paused),
            verify,
            progress: Some(&progress),
            problems: Some(&problems),
            extra_receipts: Some(&extra_receipts),
            ..TransferControl::new(&cancel)
        };
        let mut outcome = Finished {
            id,
            message: String::new(),
            folders: folder.iter().cloned().collect(),
            arrived: vec![],
            moved: vec![],
            receipts: vec![],
            recycled: 0,
            ended: true,
        };
        if kind.unpacks() {
            let only = self.edit(id, |job| job.pick.clone()).flatten();
            let switches = Switches { cancel: cancel.clone(), pause: paused.clone(), progress: progress.clone(), only, ..Switches::default() };
            self.unpack(id, kind, items, folder.as_deref(), policy, &control, &switches, &problems, &mut outcome);
            self.pass_on(id, &cancel, &mut outcome);
            return outcome;
        }
        if kind == Kind::Import {
            let switches = Switches { cancel: cancel.clone(), pause: paused.clone(), progress: progress.clone(), ..Switches::default() };
            self.import(id, items, folder.as_deref(), policy, &control, &switches, &problems, &mut outcome);
            self.pass_on(id, &cancel, &mut outcome);
            return outcome;
        }
        if kind.packs() {
            let switches = Switches { cancel: cancel.clone(), pause: paused.clone(), progress: progress.clone(), ..Switches::default() };
            self.pack(id, items, folder.as_deref(), &switches, &problems, &mut outcome);
            self.close(id, &problems, &mut outcome);
            return outcome;
        }
        let mut sources = HashSet::new();
        if kind != Kind::Copy {
            sources.extend(items.iter().filter_map(|item| item.source.parent().map(Path::to_owned)));
        }
        outcome.folders.extend(sources);
        if kind == Kind::Recycle {
            let task = self.edit(id, |job| job.task.take()).flatten();
            let switches = Switches { cancel: cancel.clone(), pause: paused.clone(), ..Switches::default() };
            if let Some(Task::Originals(originals)) = task.filter(|task| !task.holds(&switches)) {
                let source = originals.paths.into_iter().next().unwrap_or_default();
                let folder = source.parent().unwrap_or(&source).to_owned();
                let reason = "The files or the archive changed in the meantime, so everything stays".to_owned();
                problems.lock().unwrap().push(Problem { source, folder, reason, retry: false });
                self.close(id, &problems, &mut outcome);
                return outcome;
            }
            outcome.receipts = self.recycle(id, items, &control, &problems);
            self.close(id, &problems, &mut outcome);
            return outcome;
        }
        let transfer = if kind == Kind::Copy { Transfer::Copy } else { Transfer::Move };
        let (reviewed, destination_identity, reviewed_conflicts, choices) = self.edit(id, |job| (job.reviewed.clone(), job.destination_identity, job.reviewed_conflicts.clone(), job.choices.clone())).unwrap_or_default();
        if policy.is_none() {
            let mut review = file_jobs::Reviewed::new();
            let pending = items.iter().filter_map(|item| {
                let target = conflict_target(item, folder.as_deref(), &control)?;
                file_jobs::review_collisions(&item.source, &target, &control, &mut review);
                let shape = match (item.source.is_dir(), target.is_dir()) {
                    (false, false) => 1,
                    (true, true) => 2,
                    _ => 0,
                };
                Some(PendingConflict {
                    source: item.source.clone(),
                    folder: target.parent()?.to_owned(),
                    shape,
                    detail: compare_conflict(&item.source, &target),
                })
            }).collect::<VecDeque<_>>();
            if !pending.is_empty() && !cancel.load(Ordering::Acquire) {
                self.edit(id, |job| {
                    job.items = items;
                    job.conflicts = pending.len();
                    job.conflict_details = pending.front().map_or_else(String::new, |conflict| conflict.detail.clone());
                    job.pending_conflicts = pending;
                    job.conflict_step = job.conflict_step.wrapping_add(1);
                    job.reviewed_conflicts = Some(review);
                    job.phase = Phase::Asking;
                });
                outcome.ended = false;
                outcome.message = say(TAKEN, &[]);
                return outcome;
            }
        }
        if let Err(error) = self.prepare(id, kind, &items, folder.as_deref(), &choices, &control) {
            let stop = cancel.load(Ordering::Acquire);
            self.edit(id, |job| {
                job.items = items;
                job.left = job.items.len();
                job.message = if stop { String::new() } else { format!("{error:#}") };
            });
            self.close(id, &problems, &mut outcome);
            return outcome;
        }
        self.edit(id, |job| job.phase = Phase::Running);
        let mut waiting = items.into_iter();
        while let Some(item) = waiting.next() {
            if control.stopped() {
                self.edit(id, |job| job.items = std::iter::once(item).chain(waiting).collect());
                break;
            }
            let Some(target) = item.folder.clone().or_else(|| folder.clone()) else { break };
            *progress.current.lock().unwrap() =
                item.source.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let beside = item
                .source
                .parent()
                .is_some_and(|parent| super::clipboard::same_folder(parent, &target));
            let answer = (!choices.is_empty()).then(|| choices.get(&(item.source.clone(), target.clone()))).flatten();
            let result = if (beside && transfer == Transfer::Move) || answer == Some(&(Conflict::Skip, None)) {
                Ok(None)
            } else {
                let conflict = if beside { Conflict::KeepBoth } else {
                    answer.map_or(policy.unwrap_or(Conflict::Skip), |(choice, _)| *choice)
                };
                let output_name = answer.and_then(|(_, name)| name.as_deref());
                let expected = reviewed.as_ref().and_then(|review| review.get(&item.source).copied());
                if reviewed.is_some() && expected.is_none() {
                    Err(anyhow::anyhow!("This item needs a new Shelf review"))
                } else {
                    (|| {
                        let _destination = destination_identity.map(|identity| file_jobs::pin_reviewed_folder(&target, identity)).transpose()?;
                        file_jobs::transfer_with_options(&item.source, &target, transfer, conflict, &TransferControl { expected, output_name, reviewed_conflicts: reviewed_conflicts.as_ref(), ..control })
                    })()
                }
            };
            outcome.receipts.append(&mut extra_receipts.lock().unwrap());
            match result {
                Ok(Some((place, receipt))) => {
                    outcome.receipts.extend(receipt);
                    if transfer == Transfer::Move && item.source.symlink_metadata().is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
                        outcome.moved.push((item.source, place.clone()));
                    }
                    if Some(&target) == folder.as_ref() {
                        outcome.arrived.push(place);
                    }
                    self.edit(id, |job| job.done += 1);
                }
                Ok(None) => {
                    if !beside && answer.is_none() && (policy.is_none() || !choices.is_empty()) {
                        // Another item or process took the name after preflight. A retry reviews it.
                        problems.lock().unwrap().push(Problem {
                            source: item.source,
                            folder: target,
                            reason: say("This name became taken during the transfer. Try again to review the conflict.", &[]),
                            retry: true,
                        });
                    } else {
                        self.edit(id, |job| job.skipped += 1);
                    }
                }
                Err(error) => {
                    let lost = file_jobs::drive_lost(&error);
                    if lost || cancel.load(Ordering::Acquire) {
                        self.edit(id, |job| {
                            job.items = std::iter::once(item).chain(waiting).collect();
                            if lost {
                                job.message = say("Stopped. The drive is full or unavailable · {}", &[&format!("{error:#}")]);
                            }
                        });
                        break;
                    }
                    problems.lock().unwrap().push(Problem {
                        source: item.source,
                        folder: target,
                        reason: format!("{error:#}"),
                        retry: true,
                    });
                }
            }
            self.edit(id, |job| job.left = job.left.saturating_sub(1));
        }
        // Gone before the job counts as finished, also when the app is closing.
        drop(staging);
        if transfer == Transfer::Move && !outcome.moved.is_empty() {
            crate::shelf::moved_away(outcome.moved.iter().map(|(source, _)| source.clone()).collect());
        }
        if let Some(reviewed) = reviewed.filter(|_| transfer == Transfer::Move) {
            let moved: file_jobs::Reviewed = outcome.moved.iter().filter_map(|(source, _)| {
                reviewed.get(source).map(|identity| (source.clone(), *identity))
            }).collect();
            if !moved.is_empty() {
                crate::shelf::settled_moves(moved);
            }
        }
        self.close(id, &problems, &mut outcome);
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    fn unpack(
        &self,
        id: i32,
        kind: Kind,
        items: Vec<Item>,
        folder: Option<&Path>,
        policy: Option<Conflict>,
        control: &TransferControl<'_>,
        switches: &Switches,
        problems: &Mutex<Vec<Problem>>,
        outcome: &mut Finished,
    ) {
        let canceled = || switches.cancel.load(Ordering::Acquire);
        // Several selected parts of one archive are one job.
        let mut seen = HashSet::new();
        let items: Vec<_> = items
            .into_iter()
            .map(|item| Item { source: unpack::lead(&item.source), ..item })
            .filter(|item| seen.insert(item.source.clone()))
            .collect();
        self.edit(id, |job| {
            if job.unpacked.is_empty() && job.done == 0 {
                if !job.named {
                    job.title = title(kind, &items, folder, switches.only.as_deref());
                }
                job.total = items.len();
                job.left = items.len();
            }
        });
        let shape = match kind {
            Kind::Extract(shape) => Some(shape),
            _ => None,
        };
        let failed = |item: &Item, place: &Path, error: &anyhow::Error| {
            let (source, folder, retry) = (item.source.clone(), place.into(), !unpack::locked(error));
            problems.lock().unwrap().push(Problem { source, folder, reason: format!("{error:#}"), retry });
        };
        let place_of = |item: &Item| {
            let beside = item.source.parent().unwrap_or(&item.source);
            item.folder.as_deref().or(folder).unwrap_or(beside).to_owned()
        };
        // Look at every archive before anything is written.
        let mut plans = Vec::new();
        let (mut work, mut taken) = (0, 0);
        let mut known = self.edit(id, |job| job.secrets.clone()).unwrap_or_default();
        let mut needed = std::collections::HashMap::<Option<u32>, (PathBuf, u64)>::new();
        for item in items {
            let place = place_of(&item);
            if control.stopped() {
                plans.push((item, place, None, Switches::default()));
                continue;
            }
            let plan = unpack::unlock(&item.source, &mut known, switches).and_then(|secret| {
                let switches = Switches { secret, ..switches.clone() };
                let forecast = unpack::forecast(&item.source, shape.map(|shape| (place.as_path(), shape)), &switches)?;
                Ok((forecast, switches))
            });
            match plan {
                Ok((forecast, switches)) => {
                    work += forecast.work;
                    taken += forecast.taken;
                    let volume = shape.and_then(|_| file_jobs::volume_of(&place));
                    needed.entry(volume).or_insert((place.clone(), 0)).1 += forecast.needed.unwrap_or(0);
                    plans.push((item, place, forecast.needed, switches));
                }
                Err(_) if canceled() => plans.push((item, place, None, Switches::default())),
                Err(error) => failed(&item, &place, &error),
            }
        }
        self.edit(id, |job| job.secrets = known);
        let back = |plans: Vec<(Item, PathBuf, Option<u64>, Switches)>| plans.into_iter().map(|(item, ..)| item).collect::<Vec<_>>();
        if policy.is_none() && taken > 0 && !canceled() {
            self.edit(id, |job| {
                job.problems.append(&mut problems.lock().unwrap());
                job.items = back(plans);
                job.conflicts = taken;
                job.phase = Phase::Asking;
            });
            outcome.ended = false;
            outcome.message = say(TAKEN, &[]);
            return;
        }
        let full = shape.and_then(|_| {
            needed.values().find_map(|(place, bytes)| {
                let free = file_jobs::free_space(place)?;
                (*bytes > free).then(|| {
                    let (bytes, free) = (crate::format_bytes(*bytes), crate::format_bytes(free));
                    format!("Not enough space. The files need {bytes} and the drive has {free} free")
                })
            })
        });
        if let Some(message) = full {
            self.edit(id, |job| {
                job.items = back(plans);
                job.message = message;
            });
            self.close(id, problems, outcome);
            return;
        }
        let mut waiting = self.edit(id, |job| {
            job.bytes = work;
            job.phase = Phase::Running;
            job.left = plans.len();
            std::mem::take(&mut job.unpacked)
        }).unwrap_or_default();
        let mut placed = Placed::default();
        let mut undecided = Vec::new();
        let mut settle = |unpacked: Unpacked, placed: &mut Placed| {
            if policy.is_none() && unpacked.taken() > 0 {
                undecided.push(unpacked);
                return;
            }
            // Only a name that was taken in the last moment is still open here.
            if let Err(error) = unpacked.place(policy.unwrap_or(Conflict::KeepBoth), control, placed) {
                let source = unpacked.folder().to_owned();
                problems.lock().unwrap().push(Problem { folder: source.clone(), source, reason: format!("{error:#}"), retry: false });
            }
        };
        for unpacked in waiting.drain(..) {
            settle(unpacked, &mut placed);
        }
        let mut plans = plans.into_iter();
        while let Some((item, place, size, switches)) = plans.next() {
            if control.stopped() {
                self.edit(id, |job| job.items = std::iter::once(item).chain(back(plans.collect())).collect());
                break;
            }
            let result = match shape {
                Some(shape) => unpack::unpack(&item.source, &place, shape, size, &switches),
                None => Ok(unpack::test(&item.source, size, &switches)),
            };
            let result = result.and_then(|mut end| match end.failure.take() {
                // What could be read from a damaged archive is still worth having.
                Some(error) if canceled() || file_jobs::drive_lost(&error) => Err(error),
                failure => {
                    problems.lock().unwrap().append(&mut end.problems);
                    if let Some(unpacked) = end.unpacked {
                        settle(unpacked, &mut placed);
                    }
                    failure.map_or(Ok(()), Err)
                }
            });
            let lost = result.as_ref().is_err_and(file_jobs::drive_lost);
            if canceled() || lost {
                self.edit(id, |job| {
                    job.items = std::iter::once(item).chain(back(plans.collect())).collect();
                    if let (true, Err(error)) = (lost, &result) {
                        job.message = say("Stopped. The drive is full or unavailable · {}", &[&format!("{error:#}")]);
                    }
                });
                break;
            }
            if let Err(error) = &result {
                failed(&item, &place, error);
            }
            self.edit(id, |job| {
                job.done += usize::from(result.is_ok());
                job.left = job.left.saturating_sub(1);
            });
        }
        outcome.arrived = placed.arrived;
        outcome.receipts = placed.receipts;
        let asks = !undecided.is_empty() && !canceled();
        if asks {
            let taken = undecided.iter().map(Unpacked::taken).sum();
            self.edit(id, |job| {
                job.problems.append(&mut problems.lock().unwrap());
                job.skipped += placed.skipped;
                job.conflicts = taken;
                job.unpacked = undecided;
                job.phase = Phase::Asking;
            });
            outcome.ended = false;
            outcome.message = say(TAKEN, &[]);
            return;
        }
        drop(undecided);
        self.edit(id, |job| job.skipped += placed.skipped);
        self.close(id, problems, outcome);
    }

    /// Hands the files over that were only prepared for something else.
    fn pass_on(&self, id: i32, cancel: &AtomicBool, outcome: &mut Finished) {
        let Some(then) = self.edit(id, |job| job.then.take_if(|_| outcome.ended)).flatten() else { return };
        outcome.receipts.clear();
        outcome.folders.clear();
        let files = std::mem::take(&mut outcome.arrived);
        if !cancel.load(Ordering::Acquire) {
            let told = then(files);
            outcome.message = self.edit(id, |job| {
                job.message = if job.phase == Phase::Done { told } else { format!("{told} · {}", job.message) };
                job.message.clone()
            }).unwrap_or_default();
        }
    }

    /// Copies from a phone. Every chosen item gets its place when it is complete.
    /// When the phone goes away, finished files stay and the others wait for another try.
    #[allow(clippy::too_many_arguments)]
    fn import(
        &self,
        id: i32,
        items: Vec<Item>,
        folder: Option<&Path>,
        policy: Option<Conflict>,
        control: &TransferControl<'_>,
        switches: &Switches,
        problems: &Mutex<Vec<Problem>>,
        outcome: &mut Finished,
    ) {
        let wait = |items: Vec<Item>, message: String| self.edit(id, |job| {
            job.items = items;
            job.message = message;
        });
        let taken = items.iter().filter(|item| conflicts(item, folder, control)).count();
        if policy.is_none() && taken > 0 && !control.stopped() {
            self.edit(id, |job| {
                job.items = items;
                job.conflicts = taken;
                job.phase = Phase::Asking;
            });
            outcome.ended = false;
            outcome.message = say(TAKEN, &[]);
            return;
        }
        let mut plans = Vec::new();
        let mut waiting = items.into_iter();
        while let Some(item) = waiting.next() {
            let Some(place) = item.folder.clone().or_else(|| folder.map(Path::to_owned)) else { continue };
            match phones::walk(&item.source, &switches.cancel) {
                Ok(found) => plans.push((item, place, found)),
                Err(error) if phones::lost(&error) || control.stopped() => {
                    let message = if control.stopped() { String::new() } else { error.to_string() };
                    wait(plans.into_iter().map(|(item, ..)| item).chain([item]).chain(waiting).collect(), message);
                    return self.close(id, problems, outcome);
                }
                Err(error) => {
                    let reason = match error.kind() {
                        std::io::ErrorKind::NotFound => "It is no longer on the phone".into(),
                        _ => error.to_string(),
                    };
                    problems.lock().unwrap().push(Problem { source: item.source, folder: place, reason, retry: true });
                }
            }
        }
        let bytes: u64 = plans.iter().flat_map(|(.., found)| found).filter_map(|found| found.item.size).sum();
        if let Some(free) = plans.first().and_then(|(_, place, _)| file_jobs::free_space(place)).filter(|free| bytes > *free) {
            let (bytes, free) = (crate::format_bytes(bytes), crate::format_bytes(free));
            wait(plans.into_iter().map(|(item, ..)| item).collect(), format!("Not enough space. The files need {bytes} and the drive has {free} free"));
            return self.close(id, problems, outcome);
        }
        self.edit(id, |job| {
            job.bytes = bytes;
            job.phase = Phase::Running;
            job.left = plans.len();
        });
        let mut placed = Placed::default();
        let mut plans = plans.into_iter();
        while let Some((item, place, found)) = plans.next() {
            let mut halt = None;
            let mut rest = Vec::new();
            let result = if control.stopped() { Err(anyhow::anyhow!("Canceled")) } else {
                self.bring(&item, &place, &found, policy, control, switches, &mut placed, &mut rest, &mut halt)
            };
            let mut again = Vec::new();
            let mut failed = usize::from(result.is_err());
            for (source, folder, reason) in rest {
                if halt.is_some() && reason.is_empty() {
                    again.push(Item { source, folder: Some(folder) });
                } else {
                    failed += 1;
                    problems.lock().unwrap().push(Problem { source, folder, reason, retry: true });
                }
            }
            let canceled = switches.cancel.load(Ordering::Acquire);
            match result {
                Err(_) if canceled => again = vec![item],
                Err(error) if file_jobs::drive_lost(&error) => {
                    halt = Some(say("Stopped. The drive is full or unavailable · {}", &[&format!("{error:#}")]));
                    again = vec![item];
                }
                Err(error) => problems.lock().unwrap().push(Problem { source: item.source, folder: place, reason: format!("{error:#}"), retry: true }),
                Ok(()) => {}
            }
            if canceled || halt.is_some() {
                wait(again.into_iter().chain(plans.map(|(item, ..)| item)).collect(), halt.unwrap_or_default());
                break;
            }
            self.edit(id, |job| {
                job.done += usize::from(failed == 0);
                job.left = job.left.saturating_sub(1);
            });
        }
        outcome.arrived = placed.arrived;
        outcome.receipts = placed.receipts;
        self.edit(id, |job| job.skipped += placed.skipped);
        self.close(id, problems, outcome);
    }

    /// Copies one item into a hidden folder and gives it its place. `rest` gets the files that did not arrive,
    /// with a reason when only that file has a problem.
    #[allow(clippy::too_many_arguments)]
    fn bring(
        &self,
        item: &Item,
        place: &Path,
        found: &[phones::Found],
        policy: Option<Conflict>,
        control: &TransferControl<'_>,
        switches: &Switches,
        placed: &mut Placed,
        rest: &mut Vec<(PathBuf, PathBuf, String)>,
        halt: &mut Option<String>,
    ) -> anyhow::Result<()> {
        // A file that is tried again may belong into a folder that was not made yet.
        if item.folder.is_some() {
            std::fs::create_dir_all(place)?;
        }
        let hidden = unpack::hidden(place)?;
        let above = item.source.parent().unwrap_or(&item.source);
        let mut missing: Vec<(&Path, String)> = Vec::new();
        for found in found {
            let inside = found.path.strip_prefix(above)?;
            let target = hidden.root().join(inside);
            if found.item.folder {
                std::fs::create_dir(&target)?;
                continue;
            }
            if halt.is_some() {
                missing.push((&found.path, String::new()));
                continue;
            }
            found.item.name.clone_into(&mut switches.progress.current.lock().unwrap());
            match phones::fetch(found, &target, switches) {
                Ok(()) => {}
                Err(error) if switches.cancel.load(Ordering::Acquire) => return Err(error.into()),
                Err(error) if phones::lost(&error) => {
                    *halt = Some("The phone was disconnected. Finished files stay. Connect it again and choose Retry for the others".into());
                    missing.push((&found.path, String::new()));
                }
                Err(error) => {
                    let error = anyhow::Error::from(error);
                    anyhow::ensure!(!file_jobs::drive_lost(&error), error);
                    missing.push((&found.path, format!("{error:#}")));
                }
            }
        }
        let single = !found[0].item.folder;
        let mut name = PathBuf::from(&found[0].item.name);
        let arrived = missing.len() < found.iter().filter(|found| !found.item.folder).count();
        // An empty folder is worth keeping, but not the empty rest of one that never arrived.
        if arrived || missing.is_empty() {
            let mut own = Placed::default();
            hidden.place(policy.unwrap_or(Conflict::KeepBoth), control, &mut own)?;
            if let Some(last) = own.arrived.first().and_then(|path| path.file_name()) {
                name = last.into();
            }
            placed.arrived.append(&mut own.arrived);
            placed.receipts.append(&mut own.receipts);
            placed.skipped += own.skipped;
        }
        for (path, reason) in missing {
            // The folder may have got another name, because its own was taken.
            let folder = if single { place.to_owned() } else {
                let inside = path.strip_prefix(&item.source)?;
                place.join(&name).join(inside.parent().unwrap_or(Path::new("")))
            };
            rest.push((path.to_owned(), folder, reason));
        }
        Ok(())
    }

    /// Makes a new archive or changes one.
    fn pack(&self, id: i32, items: Vec<Item>, folder: Option<&Path>, switches: &Switches, problems: &Mutex<Vec<Problem>>, outcome: &mut Finished) {
        let Some(task) = self.edit(id, |job| job.task.take()).flatten() else { return };
        let paths: Vec<_> = items.iter().map(|item| item.source.clone()).collect();
        let mut found = Vec::new();
        let begin = |bytes: u64, least: u64, place: &Path| {
            if let Some(free) = file_jobs::free_space(place).filter(|free| least > *free) {
                let (least, free) = (crate::format_bytes(least), crate::format_bytes(free));
                anyhow::bail!("Not enough space. The archive needs {least} or more and the drive has {free} free");
            }
            self.edit(id, |job| {
                job.bytes = bytes;
                job.phase = Phase::Running;
            });
            Ok(())
        };
        let done = match (&task, folder, paths.first()) {
            (Task::Pack(recipe), Some(folder), _) => pack::plan_for(&paths, switches, &mut found).and_then(|plan| {
                let (print, bytes) = (plan.print, plan.bytes);
                begin(bytes, plan.least(), folder)?;
                let made = pack::create(plan, recipe, folder, switches, &mut found)?;
                let name = made.files[0].file_name().unwrap_or_default().to_string_lossy().into_owned();
                let mut message = match made.files.len() {
                    1 => format!("Created {name}"),
                    parts => format!("Created {} in {parts} parts", name.trim_end_matches(".001")),
                };
                message.push_str(&format!(" · {} · {}", crate::plural(made.count as usize, "file"), crate::format_bytes(made.size)));
                if bytes > made.size && bytes > 0 {
                    message.push_str(&format!(", {}% smaller", (bytes - made.size) * 100 / bytes));
                }
                // Files that are missing in the archive must never be lost with the rest.
                let inside = made.files.iter().any(|file| paths.iter().any(|path| file.starts_with(path)));
                let archive = made.files.iter().map(|file| Ok((file.clone(), file_jobs::file_identity(file)?))).collect::<anyhow::Result<Vec<_>>>();
                let originals = archive.ok().filter(|_| found.is_empty() && !inside).map(|archive| Originals { paths: paths.clone(), print, archive });
                self.edit(id, |job| job.originals = originals);
                outcome.arrived = made.files;
                outcome.receipts = made.receipts;
                Ok(message)
            }),
            (Task::Change(change), _, Some(archive)) => {
                (|| {
                    let mut switches = switches.clone();
                    if matches!(change, Change::Add { .. }) {
                        let mut known = self.edit(id, |job| job.secrets.clone()).unwrap_or_default();
                        switches.secret = unpack::unlock(archive, &mut known, &switches)?;
                    }
                    let bytes = edit::work(archive, change, &switches)?;
                    begin(bytes, archive.metadata()?.len(), archive.parent().unwrap_or(archive))?;
                    let made = edit::change(archive, change, &switches, &mut found)?;
                    let count = crate::plural(made.count, "file");
                    let mut message = match change {
                        Change::Add { .. } => format!("Added {count}"),
                        Change::Rename { from, to } => {
                            let last = |name: &str| name.rsplit('/').next().unwrap_or_default().to_owned();
                            format!("Renamed {} to {}", last(from), last(to))
                        }
                        Change::Delete(_) => format!("Deleted {count}"),
                    };
                    if let Some(folder) = made.backup.as_deref().and_then(Path::parent).and_then(Path::file_name) {
                        message.push_str(&format!(" · The archive as it was is in {}", folder.to_string_lossy()));
                    }
                    Ok(message)
                })()
            }
            _ => Err(anyhow::anyhow!("Nothing to do")),
        };
        problems.lock().unwrap().append(&mut found);
        self.edit(id, |job| match done {
            Ok(message) => {
                job.done = job.total;
                job.message = message;
            }
            Err(error) => {
                job.items = items;
                if !switches.cancel.load(Ordering::Acquire) {
                    job.message = format!("{error:#}");
                }
                // A password never waits for a second try.
                job.task = Some(task).filter(|task| !matches!(task, Task::Pack(recipe) if !recipe.secret.is_empty()));
            }
        });
    }

    fn prepare(&self, id: i32, kind: Kind, items: &[Item], folder: Option<&Path>, choices: &Choices, control: &TransferControl<'_>) -> anyhow::Result<()> {
        let mut destinations = std::collections::HashMap::<_, Vec<_>>::new();
        for item in items {
            let Some(target) = item.folder.as_deref().or(folder) else { continue };
            if choices.get(&(item.source.clone(), target.to_owned())) == Some(&(Conflict::Skip, None)) {
                continue;
            }
            destinations.entry(target).or_default().push(&item.source);
        }
        let mut volumes = std::collections::HashMap::new();
        let mut bytes = 0u64;
        for (place, sources) in destinations {
            let volume = file_jobs::volume_of(place);
            let data: Vec<_> = sources.into_iter().filter(|source| {
                kind == Kind::Copy
                    || source.parent().and_then(file_jobs::volume_of).is_none_or(|from| Some(from) != volume)
            }).cloned().collect();
            let (_, needed) = file_jobs::measure(&data, control)?;
            bytes = bytes.saturating_add(needed);
            if let Some(free) = file_jobs::free_space(place) {
                let required = volumes.entry((volume, volume.is_none().then_some(place))).or_insert(0u64);
                *required = required.saturating_add(needed);
                ensure!(*required <= free, say("Not enough space. This needs {} and the drive has {} free",
                    &[&crate::format_bytes(*required), &crate::format_bytes(free)]));
            }
        }
        self.edit(id, |job| {
            job.bytes = bytes;
            job.verify |= kind == Kind::Move && bytes > 0;
        });
        Ok(())
    }

    fn recycle(&self, id: i32, items: Vec<Item>, control: &TransferControl<'_>, problems: &Mutex<Vec<Problem>>) -> Vec<Receipt> {
        self.edit(id, |job| job.phase = Phase::Running);
        let paths: Vec<_> = items.into_iter().map(|item| item.source).collect();
        let mut handled = HashSet::new();
        let reviewed = self.edit(id, |job| job.reviewed.clone()).flatten();
        let receipts = file_jobs::recycle_checked(&paths, reviewed.as_deref(), control, |path, result| {
            handled.insert(path.to_owned());
            if let Err(error) = &result {
                let (reason, retry) = file_jobs::recycle_problem(error);
                problems.lock().unwrap().push(Problem {
                    source: path.to_owned(),
                    folder: path.parent().unwrap_or(path).to_owned(),
                    reason,
                    retry,
                });
            }
            self.edit(id, |job| {
                job.done += usize::from(result.is_ok());
                job.left = job.left.saturating_sub(1);
            });
        });
        self.edit(id, |job| {
            job.items = paths
                .into_iter()
                .filter(|path| !handled.contains(path))
                .map(|source| Item { source, folder: None })
                .collect();
        });
        receipts
    }

    fn close(&self, id: i32, problems: &Mutex<Vec<Problem>>, outcome: &mut Finished) {
        let undoable = outcome.receipts.len();
        let found = std::mem::take(&mut *problems.lock().unwrap());
        let cut = self.edit(id, |job| {
            job.problems.extend(found);
            job.left = job.items.len();
            job.secrets.clear();
            job.speed = 0.;
            let failed = job.problems.len();
            job.phase = if job.cancel.load(Ordering::Acquire) && job.left > 0 {
                Phase::Canceled
            } else if job.left > 0 || failed > 0 {
                Phase::Problems
            } else {
                Phase::Done
            };
            if job.phase == Phase::Done {
                job.reviewed = None;
                job.reviewed_conflicts = None;
                job.pending_conflicts.clear();
                job.choices.clear();
            }
            let packs = job.kind.packs();
            let stopped = std::mem::take(&mut job.message);
            let files = job.progress.files.load(Ordering::Relaxed);
            let plural = words::count;
            let mut parts = match job.kind {
                Kind::Recycle => vec![say("{} sent to the Windows Recycle Bin", &[&job.done])],
                Kind::Extract(_) => vec![say("{} extracted", &[&plural(files, "file")])],
                Kind::Import => vec![say("{} copied from the phone", &[&plural(files, "file")])],
                Kind::Test if job.phase == Phase::Done => vec![say("No problems found in {}", &[&plural(files, "file")])],
                Kind::Test => vec![say("{} right", &[&plural(files, "file")])],
                _ if packs => vec![],
                _ => vec![say("{} completed", &[&job.done]), say("{} skipped", &[&job.skipped]), say("{} failed", &[&failed])],
            };
            if job.kind.unpacks() || job.kind == Kind::Import {
                if job.phase == Phase::Canceled && job.kind != Kind::Import {
                    parts.clear();
                }
                if job.skipped > 0 {
                    parts.push(say("{} left out, because the name is taken", &[&job.skipped]));
                }
                if failed > 0 {
                    parts.push(plural(failed as u64, "problem"));
                }
            }
            if job.kind == Kind::Recycle && failed > 0 {
                parts.push(say("{} failed", &[&failed]));
            }
            if packs && failed > 0 {
                parts.push(say("{} left out", &[&plural(failed as u64, "item")]));
            }
            if job.left > 0 && !packs {
                parts.push(match job.kind {
                    Kind::Extract(_) => say("{} not extracted", &[&plural(job.left as u64, "archive")]),
                    Kind::Test => say("{} not tested", &[&plural(job.left as u64, "archive")]),
                    _ => say("{} not started", &[&job.left]),
                });
            }
            if matches!(job.kind, Kind::Copy | Kind::Move | Kind::Recycle) {
                let completed = job.done.saturating_sub(job.previous_done);
                if job.kind == Kind::Recycle {
                    outcome.recycled = completed;
                }
                if let Some(note) = super::transfers::undo_notice(completed, undoable, job.kind == Kind::Recycle) {
                    parts.push(note);
                }
            }
            if !stopped.is_empty() {
                parts.insert(0, stopped);
            } else if job.phase == Phase::Canceled {
                parts.insert(0, say("Canceled", &[]));
            }
            job.message = parts.join(" · ");
            outcome.message = job.message.clone();
            if let [problem] = job.problems.as_slice() {
                outcome.message.push_str(&format!(" · {}", problem.reason));
            }
            job.cut.take().filter(|_| job.phase == Phase::Done && job.skipped == 0)
        });
        if let Some(token) = cut.flatten() {
            super::clipboard::finish_cut(token);
        }
    }
}

fn conflicts(item: &Item, folder: Option<&Path>, control: &TransferControl<'_>) -> bool {
    conflict_target(item, folder, control).is_some()
}

fn conflict_target(item: &Item, folder: Option<&Path>, control: &TransferControl<'_>) -> Option<PathBuf> {
    if control.stopped() {
        return None;
    }
    let (folder, name) = item.folder.as_deref().or(folder).zip(item.source.file_name())?;
    let target = folder.join(name);
    (target.symlink_metadata().is_ok()
        && !item.source.parent().is_some_and(|parent| super::clipboard::same_folder(parent, folder))).then_some(target)
}

fn compare_conflict(source: &Path, target: &Path) -> String {
    let describe = |path: &Path| {
        let Ok(metadata) = path.symlink_metadata() else { return "Metadata unavailable".to_owned() };
        if metadata.is_symlink() { return "Link".to_owned(); }
        let kind = if metadata.is_dir() { "Folder".to_owned() } else { crate::format_bytes(metadata.len()) };
        let time = metadata.modified().ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
        time.map_or_else(|| kind.clone(), |time| format!("{kind} · {}", crate::format_timestamp(time.as_secs())))
    };
    let name = target.file_name().unwrap_or(target.as_os_str()).to_string_lossy();
    let time = |path: &Path| path.symlink_metadata().and_then(|metadata| metadata.modified()).ok();
    let newer = match time(source).zip(time(target)).map(|(source, target)| source.cmp(&target)) {
        Some(std::cmp::Ordering::Greater) => "source",
        Some(std::cmp::Ordering::Less) => "existing",
        _ => "",
    };
    format!("{name}\n{}\n{}\n{newer}", describe(source), describe(target))
}

impl Task {
    fn title(&self, items: &[Item]) -> String {
        let last = |name: &str| name.rsplit('/').next().unwrap_or_default().to_owned();
        let archive = items.first().and_then(|item| item.source.file_name()).unwrap_or_default().to_string_lossy();
        match self {
            Self::Pack(recipe) => format!("Compress {} to {}.{}", what(items), recipe.name, recipe.container.extension()),
            Self::Change(Change::Add { paths, .. }) => match paths.as_slice() {
                [path] => format!("Add {} to {archive}", path.file_name().unwrap_or_default().to_string_lossy()),
                _ => format!("Add {} items to {archive}", paths.len()),
            },
            Self::Change(Change::Rename { from, .. }) => format!("Rename {} in {archive}", last(from)),
            Self::Change(Change::Delete(names)) => match names.as_slice() {
                [name] => format!("Delete {} from {archive}", last(name)),
                _ => format!("Delete {} items from {archive}", names.len()),
            },
            Self::Originals(_) => title(Kind::Recycle, items, None, None),
        }
    }

    fn holds(&self, switches: &Switches) -> bool {
        let Self::Originals(originals) = self else { return true };
        originals.archive.iter().all(|(file, identity)| file_jobs::file_identity(file).is_ok_and(|now| now == *identity))
            && pack::unchanged(&originals.paths, originals.print, switches)
    }
}

const TAKEN: &str = "Some names are already in use. Choose what to do in Transfers";

fn what(items: &[Item]) -> String {
    match items {
        [item] => item.source.file_name().unwrap_or(item.source.as_os_str()).to_string_lossy().into_owned(),
        _ => words::count(items.len() as u64, "item"),
    }
}

fn title(kind: Kind, items: &[Item], folder: Option<&Path>, pick: Option<&Pick>) -> String {
    let what = match pick {
        Some(pick) => {
            let chosen = pick.names().next().filter(|_| pick.count() == 1).and_then(|name| name.rsplit('/').next()).map(str::to_owned);
            say("{} from {}", &[&chosen.unwrap_or_else(|| words::count(pick.count() as u64, "item")), &what(items)])
        }
        None => what(items),
    };
    let place = folder.map(|folder| folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy().into_owned());
    match (kind, place) {
        (Kind::Copy | Kind::Import, Some(place)) => say("Copy {} to {}", &[&what, &place]),
        (Kind::Move, Some(place)) => say("Move {} to {}", &[&what, &place]),
        (Kind::Extract(_), Some(place)) => say("Extract {} to {}", &[&what, &place]),
        (Kind::Extract(_), None) => say("Extract {}", &[&what]),
        (Kind::Test, _) => say("Test {}", &[&what]),
        _ => say("Move {} to the Recycle Bin", &[&what]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::mpsc};

    struct Bench {
        queue: Arc<Queue>,
        runtime: tokio::runtime::Runtime,
        ends: mpsc::Receiver<Finished>,
        report: Arc<Report>,
        root: tempfile::TempDir,
    }

    impl Bench {
        fn new() -> Self {
            let (send, ends) = mpsc::channel();
            let send = Mutex::new(send);
            Self {
                queue: Arc::default(),
                runtime: tokio::runtime::Runtime::new().unwrap(),
                ends,
                report: Arc::new(move |end| {
                    let _ = send.lock().unwrap().send(end);
                }),
                root: tempfile::tempdir().unwrap(),
            }
        }
        fn folder(&self, name: &str) -> PathBuf {
            let path = self.root.path().join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }
        fn start(&self, kind: Kind, paths: Vec<PathBuf>, folder: &Path, policy: Option<Conflict>) -> i32 {
            let request = Request { policy, ..Request::new(kind, paths, Some(folder.into())) };
            self.queue.add(request, self.runtime.handle(), self.report.clone())
        }
        fn end(&self) -> Finished {
            self.ends.recv_timeout(Duration::from_secs(20)).unwrap()
        }
        fn go(&self) {
            self.queue.pump(self.runtime.handle(), &self.report);
        }
    }

    #[test]
    fn replacement_cannot_touch_a_different_destination_after_review() {
        let bench = Bench::new();
        let source = bench.folder("from").join("report.txt");
        let folder = bench.folder("to");
        let target = folder.join("report.txt");
        fs::write(&source, b"incoming").unwrap();
        fs::write(&target, b"reviewed").unwrap();
        let id = bench.start(Kind::Copy, vec![source], &folder, None);
        assert!(!bench.end().ended);
        fs::rename(&target, folder.join("reviewed.txt")).unwrap();
        fs::write(&target, b"new").unwrap();
        bench.queue.decide(id, Conflict::Replace);
        bench.go();
        let end = bench.end();
        assert!(end.receipts.is_empty() && end.message.contains("changed after conflict review"));
        assert_eq!(fs::read(&target).unwrap(), b"new");
    }

    #[test]
    fn a_name_taken_by_an_earlier_item_can_be_reviewed_on_retry() {
        let bench = Bench::new();
        let first = bench.folder("first").join("report.txt");
        let second = bench.folder("second").join("report.txt");
        let target = bench.folder("to");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, b"second").unwrap();
        let id = bench.start(Kind::Copy, vec![first, second], &target, None);
        let partial = bench.end();
        assert!(partial.ended && partial.message.contains("became taken"), "{}", partial.message);
        assert_eq!(partial.receipts.len(), 1);
        assert_eq!(fs::read(target.join("report.txt")).unwrap(), b"first");

        bench.queue.settle(id);
        bench.queue.retry(id);
        bench.go();
        assert!(!bench.end().ended);
        let step = bench.queue.edit(id, |job| job.conflict_step).unwrap();
        bench.queue.decide_item(id, step, 6, "second report.txt", false).unwrap();
        bench.go();
        assert_eq!(bench.end().receipts.len(), 1);
        assert_eq!(fs::read(target.join("report.txt")).unwrap(), b"first");
        assert_eq!(fs::read(target.join("second report.txt")).unwrap(), b"second");
    }

    #[test]
    fn per_item_answers_rename_keep_and_skip_without_changing_existing_files() {
        let bench = Bench::new();
        let source = bench.folder("from");
        let target = bench.folder("to");
        let names = ["one.txt", "two.txt", "three.txt"];
        for name in names {
            fs::write(source.join(name), b"incoming").unwrap();
            fs::write(target.join(name), b"existing").unwrap();
        }
        let id = bench.start(Kind::Copy, names.iter().map(|name| source.join(name)).collect(), &target, None);
        assert!(!bench.end().ended);
        let step = bench.queue.edit(id, |job| job.conflict_step).unwrap();
        assert!(bench.queue.decide_item(id, step, 6, "NUL.txt", false).is_err());
        assert!(bench.queue.decide_item(id, step, 6, "ONE.txt", false).is_err());
        bench.queue.decide_item(id, step, 6, "renamed.txt", false).unwrap();
        assert!(bench.queue.decide_item(id, step.wrapping_add(1), 6, "RENAMED.txt", false).is_err());
        bench.queue.decide_item(id, step, 5, "", true).unwrap();
        bench.queue.decide_item(id, step.wrapping_add(1), 4, "", false).unwrap();
        bench.queue.decide_item(id, step.wrapping_add(2), 3, "", true).unwrap();
        bench.go();
        let end = bench.end();
        assert_eq!(end.receipts.len(), 2, "{}", end.message);
        assert_eq!(fs::read(target.join("renamed.txt")).unwrap(), b"incoming");
        for name in names {
            assert_eq!(fs::read(target.join(name)).unwrap(), b"existing");
        }
        assert_eq!(fs::read_dir(&target).unwrap().count(), 5);
    }

    #[test]
    fn merge_keeps_replacement_and_new_file_receipts_in_undo_order() {
        let bench = Bench::new();
        let source = bench.folder("from/album");
        let folder = bench.folder("to");
        let target = bench.folder("to/album");
        fs::write(source.join("taken.txt"), b"incoming").unwrap();
        fs::write(source.join("added.txt"), b"added").unwrap();
        fs::write(target.join("taken.txt"), b"original").unwrap();
        let id = bench.start(Kind::Copy, vec![source], &folder, None);
        assert!(!bench.end().ended);
        bench.queue.decide(id, Conflict::Replace);
        bench.go();
        let mut end = bench.end();
        assert_eq!(end.receipts.len(), 3, "{}", end.message);
        for receipt in end.receipts.iter_mut().rev() { receipt.toggle().unwrap(); }
        assert_eq!(fs::read(target.join("taken.txt")).unwrap(), b"original");
        assert!(!target.join("added.txt").exists());
        for receipt in &mut end.receipts { receipt.toggle().unwrap(); }
        assert_eq!(fs::read(target.join("taken.txt")).unwrap(), b"incoming");
        assert_eq!(fs::read(target.join("added.txt")).unwrap(), b"added");
    }

    #[test]
    fn bulk_skip_leaves_folder_conflicts_pending_and_excludes_skipped_bytes() {
        let bench = Bench::new();
        let source = bench.folder("from");
        let target = bench.folder("to");
        let file = source.join("taken.txt");
        let album = bench.folder("from/album");
        let destination_album = bench.folder("to/album");
        fs::write(&file, [0; 4096]).unwrap();
        fs::write(target.join("taken.txt"), b"keep").unwrap();
        fs::write(album.join("new.txt"), b"new").unwrap();
        let id = bench.start(Kind::Copy, vec![file, album], &target, None);
        assert!(!bench.end().ended);
        let step = bench.queue.edit(id, |job| job.conflict_step).unwrap();
        bench.queue.decide_item(id, step, 3, "", true).unwrap();
        assert_eq!(bench.queue.edit(id, |job| job.pending_conflicts.len()), Some(1));
        bench.queue.decide_item(id, step.wrapping_add(1), 5, "", false).unwrap();
        bench.go();
        assert!(bench.end().ended);
        assert_eq!(bench.queue.edit(id, |job| job.bytes), Some(3));
        assert_eq!(fs::read(destination_album.join("new.txt")).unwrap(), b"new");
        assert_eq!(fs::read(target.join("taken.txt")).unwrap(), b"keep");
    }

    #[test]
    fn recycle_review_errors_do_not_offer_retry() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("unreviewed.txt");
        fs::write(&path, b"keep").unwrap();
        let queue = Queue::default();
        let mut request = Request::new(Kind::Recycle, vec![path.clone()], None);
        request.reviewed = Some(Arc::new(file_jobs::Reviewed::new()));
        let id = queue.insert(request);
        assert_eq!(queue.run(id).recycled, 0);
        assert_eq!(queue.edit(id, |job| job.problems[0].retry), Some(false));
        assert!(path.exists());
    }

    #[test]
    fn recycle_retry_only_reports_new_work_and_preserves_both_undo_steps() {
        let root = tempfile::tempdir().unwrap();
        let one = root.path().join("one.txt");
        let two = root.path().join("two.txt");
        fs::write(&one, "first").unwrap();
        let queue = Queue::default();
        let id = queue.insert(Request::new(Kind::Recycle, vec![one.clone(), two.clone()], None));
        let mut first = queue.run(id);
        queue.settle(id);
        assert_eq!((first.recycled, first.receipts.len()), (1, 1));
        fs::write(&two, "second").unwrap();
        queue.retry(id);
        let mut second = queue.run(id);
        queue.settle(id);
        assert_eq!((second.recycled, second.receipts.len()), (1, 1));
        assert!(!second.message.contains("can be undone"));
        second.receipts[0].toggle().unwrap();
        assert!(!one.exists());
        first.receipts[0].toggle().unwrap();
        assert_eq!(fs::read(one).unwrap(), b"first");
        assert_eq!(fs::read(two).unwrap(), b"second");
    }

    #[test]
    fn terminal_history_is_bounded_without_losing_active_jobs_or_receipts() {
        let queue = Queue::default();
        let request = || Request::new(Kind::Recycle, vec![PathBuf::from("fixture")], None);
        let active = queue.insert(request());
        let waiting = queue.insert(request());
        queue.edit(active, |job| job.phase = Phase::Running);
        let mut last = 0;
        let held = tempfile::tempdir().unwrap();
        let path = held.path().to_owned();
        let first = queue.insert(Request { hold: Some(held), ..request() });
        queue.cancel(first);
        let started = Instant::now();
        for n in 0..3000 {
            if matches!(n, 100 | 1500 | 2999) {
                eprintln!("queue cycle {n} at {:?}", started.elapsed());
            }
            last = queue.insert(request());
            if n % 2 == 0 {
                queue.cancel(last);
            } else {
                queue.edit(last, |job| job.phase = Phase::Problems);
                queue.settle(last);
            }
        }
        assert!(!path.exists(), "evicted job still holds its temporary folder");
        queue.read(|jobs| {
            assert_eq!(jobs.len(), FINISHED + 2);
            assert_eq!(jobs[0].id, active);
            assert_eq!(jobs[1].id, waiting);
            assert!(jobs.last().unwrap().can_retry());
        });
        queue.retry(last);
        queue.clear_finished();
        queue.read(|jobs| {
            assert_eq!(jobs.len(), 3);
            assert_eq!(jobs.last().unwrap().phase, Phase::Waiting);
        });
    }

    #[test]
    fn settling_a_burst_keeps_unreported_results_until_delivery() {
        let queue = Queue::default();
        let mut ids = Vec::new();
        for _ in 0..FINISHED * 2 {
            let id = queue.insert(Request::new(Kind::Copy, vec![], None));
            queue.edit(id, |job| job.phase = Phase::Done);
            ids.push(id);
        }
        assert_eq!(queue.working(), ids.len());
        for id in ids {
            queue.settle(id);
        }
        assert_eq!(queue.working(), 0);
        queue.read(|jobs| assert_eq!(jobs.len(), FINISHED));
    }

    #[test]
    fn a_pulled_cable_keeps_finished_files_and_the_others_can_follow() {
        let bench = Bench::new();
        let (from, to) = (bench.folder("phone"), bench.folder("to"));
        let camera = from.join("Internal storage/Camera");
        fs::create_dir_all(camera.join("trip")).unwrap();
        for name in ["a.jpg", "b.jpg", "trip/c.jpg"] {
            fs::write(camera.join(name), vec![name.len() as u8; 8192]).unwrap();
        }
        let cable = phones::pretend::connect("Cable", &from);
        let source = phones::root("Cable").join("Internal storage").join("Camera");
        cable.pull_after(8192 + 5000);
        let id = bench.start(Kind::Import, vec![source.clone()], &to, None);
        let end = bench.end();
        assert!(end.message.contains("The phone was disconnected"), "{}", end.message);
        let arrived = || {
            let mut pending = vec![to.join("Camera")];
            let mut files = 0;
            while let Some(folder) = pending.pop() {
                for item in fs::read_dir(folder).unwrap().flatten() {
                    if item.path().is_dir() { pending.push(item.path()) } else {
                        assert_eq!(item.metadata().unwrap().len(), 8192, "No half file may stay");
                        files += 1;
                    }
                }
            }
            files
        };
        assert_eq!(arrived(), 1);
        assert_eq!(fs::read_dir(&to).unwrap().count(), 1, "The hidden folder goes away");

        cable.pull_after(i64::MAX);
        bench.queue.retry(id);
        bench.go();
        let end = bench.end();
        assert!(end.ended, "{}", end.message);
        assert_eq!(arrived(), 3);
        assert_eq!(fs::read(to.join("Camera/trip/c.jpg")).unwrap(), vec![10u8; 8192]);

        // A taken name is asked about, and nothing is written over.
        fs::write(to.join("a.jpg"), "mine").unwrap();
        let id = bench.start(Kind::Import, vec![source.join("a.jpg")], &to, None);
        assert!(!bench.end().ended);
        bench.queue.decide(id, Conflict::KeepBoth);
        bench.go();
        assert!(bench.end().ended);
        assert_eq!(fs::read(to.join("a.jpg")).unwrap(), b"mine");
        assert_eq!(to.join("a (2).jpg").metadata().unwrap().len(), 8192);
        assert_eq!(fs::read_dir(&camera).unwrap().count(), 3, "The phone stays as it was");
        cable.pull_after(0);
    }

    #[test]
    fn taken_names_wait_for_an_answer_and_nothing_is_overwritten() {
        let bench = Bench::new();
        let (from, to) = (bench.folder("from"), bench.folder("to"));
        for name in ["a.txt", "b.txt"] {
            fs::write(from.join(name), "new").unwrap();
        }
        fs::write(to.join("a.txt"), "old").unwrap();
        let files = vec![from.join("a.txt"), from.join("b.txt")];
        let id = bench.start(Kind::Copy, files, &to, None);
        assert!(!bench.end().ended);
        bench.queue.read(|jobs| assert_eq!((jobs[0].phase, jobs[0].conflicts), (Phase::Asking, 1)));
        assert!(!to.join("b.txt").exists(), "Nothing may start before the answer");
        bench.queue.decide(id, Conflict::KeepBoth);
        bench.go();
        let end = bench.end();
        assert!(end.message.starts_with("2 completed · 0 skipped · 0 failed"), "{}", end.message);
        assert_eq!(fs::read(to.join("a.txt")).unwrap(), b"old");
        assert_eq!(fs::read(to.join("a (2).txt")).unwrap(), b"new");
        assert_eq!(end.receipts.len(), 2);
    }

    #[test]
    fn a_finished_archive_offers_its_originals_only_while_they_match() {
        let bench = Bench::new();
        let from = bench.folder("from");
        for name in ["a.txt", "b.txt"] {
            fs::write(from.join(name), name).unwrap();
        }
        let files = vec![from.join("a.txt"), from.join("b.txt")];
        let pack = |name: &str, paths: &[PathBuf], folder: &Path, password: &str| {
            let recipe = Recipe { name: name.into(), secret: Secret::new(password), ..Recipe::default() };
            let request = Request { task: Some(Task::Pack(recipe)), ..Request::new(Kind::Pack, paths.to_vec(), Some(folder.into())) };
            bench.queue.add(request, bench.runtime.handle(), bench.report.clone())
        };
        let id = pack("two", &files, &from, "");
        let end = bench.end();
        assert!(end.message.starts_with("Created two.zip · 2 files"), "{}", end.message);
        assert_eq!((end.arrived, end.receipts.len()), (vec![from.join("two.zip")], 1));
        bench.queue.read(|jobs| assert!(jobs[0].phase == Phase::Done && jobs[0].has_originals() && jobs[0].portion() == 1.));

        // A file that changed after it was packed keeps everything in place.
        fs::write(&files[0], "changed later").unwrap();
        let request = bench.queue.originals(id).unwrap();
        assert_eq!(request.paths, files);
        assert!(bench.queue.originals(id).is_none(), "It is offered once");
        bench.queue.add(request, bench.runtime.handle(), bench.report.clone());
        let end = bench.end();
        assert!(end.message.contains("so everything stays"), "{}", end.message);
        assert!(files.iter().all(|file| file.exists()));
        bench.queue.read(|jobs| assert!(!jobs[1].can_retry()));

        // An archive inside its own source folder would go with it.
        let id = pack("inside", std::slice::from_ref(&from), &from, "");
        assert!(bench.end().message.starts_with("Created inside.zip"));
        assert!(bench.queue.originals(id).is_none());

        // A failed job with a password forgets it and cannot run again by itself.
        pack("gone", &[from.join("missing.txt")], &from, "key");
        bench.end();
        bench.queue.read(|jobs| assert!(jobs[3].phase == Phase::Problems && !jobs[3].can_retry() && jobs[3].task.is_none()));
    }

    #[test]
    fn changes_of_one_archive_follow_each_other() {
        let bench = Bench::new();
        let folder = bench.folder("box");
        let archive = folder.join("set.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        for name in ["one.txt", "two.txt", "three.txt"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, name.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        fs::write(folder.join("new.txt"), "new").unwrap();
        let changes = [
            Change::Rename { from: "one.txt".into(), to: "first.txt".into() },
            Change::Delete(vec!["two.txt".into()]),
            Change::Add { paths: vec![folder.join("new.txt")], inside: "sub".into(), replace: false },
        ];
        for change in changes {
            let request = Request { task: Some(Task::Change(change)), ..Request::new(Kind::Change, vec![archive.clone()], Some(folder.clone())) };
            bench.queue.add(request, bench.runtime.handle(), bench.report.clone());
        }
        let messages: Vec<_> = (0..3).map(|_| bench.end().message).collect();
        let said: Vec<_> = messages.iter().map(|message| message.split(" · ").next().unwrap()).collect();
        assert_eq!(said, ["Renamed one.txt to first.txt", "Deleted 1 file", "Added 1 file"]);
        let zip = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
        let mut names: Vec<_> = zip.file_names().map(|name| name.unwrap().into_owned()).collect();
        names.sort_unstable();
        assert_eq!(names, ["first.txt", "sub/new.txt", "three.txt"]);
        let backups = fs::read_dir(&folder).unwrap().filter(|entry| entry.as_ref().unwrap().path().is_dir()).count();
        assert_eq!(backups, 1);
    }

    #[test]
    fn locked_archives_ask_for_their_password_once() {
        let locked = |password: &str, name: &str| {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(name, options.with_aes_encryption(zip::AesMode::Aes256, password)).unwrap();
            std::io::Write::write_all(&mut zip, b"secret").unwrap();
            zip.start_file("open.txt", options).unwrap();
            zip.finish().unwrap().into_inner()
        };
        let bench = Bench::new();
        let to = bench.folder("to");
        let archives = ["one", "two", "three"].map(|name| bench.root.path().join(format!("{name}.zip")));
        for (archive, password) in archives.iter().zip(["key", "key", "other"]) {
            fs::write(archive, locked(password, "secret.txt")).unwrap();
        }
        let id = bench.start(Kind::Extract(Shape::Folder), archives.to_vec(), &to, None);
        let asked = |expected: (&str, bool)| {
            for _ in 0..500 {
                if bench.queue.read(|jobs| jobs[0].locked()) == Some((expected.0.into(), expected.1)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("{expected:?} was not asked");
        };
        asked(("one.zip", false));
        assert!(fs::read_dir(&to).unwrap().next().is_none(), "Nothing may start before the answer");
        bench.queue.unlock(id, Secret::new("wrong"));
        asked(("one.zip", true));
        // The same password also opens the second archive, so only the third one asks again.
        bench.queue.unlock(id, Secret::new("key"));
        asked(("three.zip", false));
        bench.queue.unlock(id, Secret::default());
        let end = bench.end();
        assert!(end.message.contains("1 problem"), "{}", end.message);
        for name in ["one", "two"] {
            assert_eq!(fs::read(to.join(name).join("secret.txt")).unwrap(), b"secret");
        }
        assert!(to.join("three/open.txt").exists() && !to.join("three/secret.txt").exists());
        bench.queue.read(|jobs| assert!(jobs[0].secrets.is_empty(), "Passwords go when the job ends"));

        let id = bench.start(Kind::Test, vec![archives[0].clone()], &to, None);
        for _ in 0..500 {
            if bench.queue.read(|jobs| jobs[1].locked().is_some()) { break }
            std::thread::sleep(Duration::from_millis(10));
        }
        bench.queue.cancel(id);
        assert!(bench.end().message.contains("ancel"));
    }

    fn left_over(folder: &Path) -> usize {
        fs::read_dir(folder).unwrap().filter(|entry| entry.as_ref().unwrap().file_name().to_string_lossy().starts_with(".velocity-")).count()
    }

    #[test]
    fn archives_ask_about_taken_names_before_or_after_unpacking() {
        // A tar file only tells its names while it is read, so its files wait in the hidden folder.
        for (kind, ready) in [("zip", 0), ("tar", 1)] {
            let bench = Bench::new();
            let to = bench.folder("to");
            let archive = bench.root.path().join(format!("trip.{kind}"));
            fs::write(&archive, unpack::tests::pack_files(kind, &[("trip/a.txt", b"new"), ("trip/b.txt", b"b")])).unwrap();
            fs::create_dir(to.join("trip")).unwrap();
            fs::write(to.join("trip/a.txt"), "old").unwrap();
            let id = bench.start(Kind::Extract(Shape::Smart), vec![archive.clone()], &to, None);
            assert!(!bench.end().ended);
            bench.queue.read(|jobs| assert_eq!((jobs[0].phase, jobs[0].conflicts), (Phase::Asking, 1), "{kind}"));
            assert_eq!(left_over(&to), ready, "{kind}");
            bench.queue.decide(id, Conflict::Skip);
            bench.go();
            let end = bench.end();
            assert!(end.message.starts_with("2 files extracted · 1 left out"), "{kind}: {}", end.message);
            assert_eq!((fs::read(to.join("trip/a.txt")).unwrap(), fs::read(to.join("trip/b.txt")).unwrap()), (b"old".to_vec(), b"b".to_vec()));
            assert_eq!((left_over(&to), end.receipts.len()), (0, 1), "{kind}");

            let id = bench.start(Kind::Extract(Shape::Smart), vec![archive], &to, None);
            assert!(!bench.end().ended);
            bench.queue.cancel(id);
            bench.queue.shut_down();
            assert_eq!(left_over(&to), 0, "{kind}");
            assert_eq!(fs::read_dir(&to).unwrap().count(), 1, "{kind}");
        }
    }

    #[test]
    fn tests_and_broken_archives_say_what_happened() {
        let bench = Bench::new();
        let to = bench.folder("to");
        let (good, bad) = (bench.root.path().join("good.7z"), bench.root.path().join("bad.zip"));
        fs::write(&good, unpack::tests::pack_files("7z", &[("a.txt", b"a"), ("b.txt", b"b")])).unwrap();
        fs::write(&bad, b"PK\x03\x04 and nothing else").unwrap();
        bench.start(Kind::Test, vec![good.clone()], &to, None);
        assert_eq!(bench.end().message, "No problems found in 2 files");
        assert_eq!(fs::read_dir(&to).unwrap().count(), 0);
        bench.start(Kind::Extract(Shape::Smart), vec![bad.clone(), good], &to, None);
        let end = bench.end();
        assert!(end.message.starts_with("2 files extracted · 1 problem"), "{}", end.message);
        assert_eq!(fs::read(to.join("good/b.txt")).unwrap(), b"b");
        bench.queue.read(|jobs| assert_eq!(jobs.last().unwrap().problems[0].source, bad));
    }

    #[test]
    fn a_locked_file_inside_a_folder_is_reported_and_can_be_retried() {
        use std::os::windows::fs::OpenOptionsExt;
        let bench = Bench::new();
        let (from, to) = (bench.folder("from/album"), bench.folder("to"));
        fs::write(from.join("good.txt"), "good").unwrap();
        fs::write(from.join("busy.txt"), "busy").unwrap();
        let lock = fs::OpenOptions::new().read(true).share_mode(0).open(from.join("busy.txt")).unwrap();
        let id = bench.start(Kind::Copy, vec![from.clone()], &to, None);
        assert!(bench.end().message.contains("1 failed"));
        assert_eq!(fs::read(to.join("album/good.txt")).unwrap(), b"good");
        assert!(!to.join("album/busy.txt").exists());
        bench.queue.read(|jobs| assert!(jobs[0].can_retry()));
        drop(lock);
        bench.queue.retry(id);
        bench.go();
        bench.end();
        assert_eq!(fs::read(to.join("album/busy.txt")).unwrap(), b"busy");
        bench.queue.read(|jobs| assert_eq!((jobs[0].phase, jobs[0].can_retry()), (Phase::Done, false)));
    }

    #[test]
    fn pause_holds_a_job_and_cancel_leaves_no_partial_files() {
        let bench = Bench::new();
        let (from, to) = (bench.folder("from"), bench.folder("to"));
        let files: Vec<_> = (0..40).map(|n| from.join(format!("{n}.bin"))).collect();
        for file in &files {
            fs::write(file, vec![7; 1024 * 1024]).unwrap();
        }
        let id = bench.start(Kind::Copy, files, &to, Some(Conflict::Skip));
        bench.queue.pause(id);
        std::thread::sleep(Duration::from_millis(250));
        let before = bench.queue.read(|jobs| jobs[0].done);
        std::thread::sleep(Duration::from_millis(150));
        bench.queue.read(|jobs| {
            assert_eq!(jobs[0].done, before);
            assert!(before < 40 && !jobs[0].phase.finished());
        });
        bench.queue.cancel(id);
        let end = bench.end();
        assert!(end.message.starts_with("Canceled"), "{}", end.message);
        let left = fs::read_dir(&to).unwrap().count();
        assert_eq!(left, bench.queue.read(|jobs| jobs[0].done), "Staging must be cleaned up");
        bench.queue.retry(id);
        bench.go();
        bench.end();
        assert_eq!(fs::read_dir(&to).unwrap().count(), 40);
    }
}
