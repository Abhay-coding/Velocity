//! Copies, moves and deletes run here in the background, two at a time, for every window.
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::ensure;

use crate::{
    archives::unpack::{self, Placed, Shape, Switches, Unpacked},
    file_jobs::{self, Conflict, Problem, Progress, Question, Receipt, Transfer, TransferControl},
};

const AT_ONCE: usize = 2;
const FINISHED: usize = 30;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Copy,
    Move,
    Recycle,
    Extract(Shape),
    /// Reads archives to their end without writing anything.
    Test,
}

impl Kind {
    fn unpacks(self) -> bool {
        matches!(self, Self::Extract(_) | Self::Test)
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
}

/// What one item of a job still needs.
#[derive(Clone)]
struct Item {
    source: PathBuf,
    /// Retried files from inside a folder go back to that folder, not to the top.
    folder: Option<PathBuf>,
}

pub(super) struct Job {
    pub id: i32,
    pub kind: Kind,
    pub folder: Option<PathBuf>,
    pub phase: Phase,
    pub title: String,
    pub conflicts: usize,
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
    items: Vec<Item>,
    policy: Option<Conflict>,
    pub verify: bool,
    cut: Option<u32>,
    _hold: Option<tempfile::TempDir>,
    /// Unpacked archives that wait for an answer about taken names.
    unpacked: Vec<Unpacked>,
    cancel: Arc<AtomicBool>,
    sample: (Instant, u64),
}

impl Job {
    /// Work done and planned, in bytes. Moves on one drive and deletes count items instead.
    pub fn portion(&self) -> f32 {
        if self.phase == Phase::Done {
            return 1.;
        }
        let part = if self.bytes == 0 {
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

    pub fn asks(&self) -> bool {
        self.phase == Phase::Asking || self.huge().is_some()
    }

    pub fn can_retry(&self) -> bool {
        self.phase.finished() && (self.left > 0 || self.problems.iter().any(|problem| problem.retry))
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
    pub ended: bool,
}

type Report = dyn Fn(Finished) + Send + Sync;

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
        let id = self.next.fetch_add(1, Ordering::Relaxed) as i32 + 1;
        let items: Vec<_> = request.paths.into_iter().map(|source| Item { source, folder: None }).collect();
        let job = Job {
            id,
            kind: request.kind,
            title: title(request.kind, &items, request.folder.as_deref()),
            folder: request.folder,
            phase: Phase::Waiting,
            conflicts: 0,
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
            items,
            policy: request.policy,
            verify: request.verify,
            cut: request.cut,
            _hold: request.hold,
            unpacked: vec![],
            cancel: Arc::default(),
            sample: (Instant::now(), 0),
        };
        {
            let mut jobs = self.jobs.lock().unwrap();
            let old = jobs.iter().filter(|job| job.phase.finished()).count();
            if old >= FINISHED {
                if let Some(index) = jobs.iter().position(|job| job.phase == Phase::Done) {
                    jobs.remove(index);
                }
            }
            jobs.push(job);
        }
        self.pump(runtime, &report);
        id
    }

    /// Starts waiting jobs while there is room. A paused job gives its place to the next one.
    pub fn pump(self: &Arc<Self>, runtime: &tokio::runtime::Handle, report: &Arc<Report>) {
        let mut jobs = self.jobs.lock().unwrap();
        let mut busy = jobs
            .iter()
            .filter(|job| matches!(job.phase, Phase::Counting | Phase::Running) && !job.is_paused())
            .count();
        for job in jobs.iter_mut().filter(|job| job.phase == Phase::Waiting && !job.is_paused()) {
            if busy >= AT_ONCE {
                break;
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

    pub fn pause(&self, id: i32) {
        self.edit(id, |job| {
            if job.huge().is_some() {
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
                job.reported = true;
                let ready = !job.unpacked.is_empty();
                job.message = if ready { "Canceled. The extracted files were removed" } else { "Canceled before it started" }.into();
            }
            if idle { std::mem::take(&mut job.unpacked) } else { vec![] }
        });
        self.discard(unpacked.unwrap_or_default());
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
            job.total = job.done + job.skipped + job.problems.len() + job.left;
            job.cancel = Arc::default();
            job.paused = Arc::default();
            job.progress = Arc::default();
            job.sample = (Instant::now(), 0);
            job.message.clear();
            job.reported = false;
            job.phase = Phase::Waiting;
        });
    }

    pub fn clear_finished(&self) {
        self.jobs.lock().unwrap().retain(|job| !job.phase.finished());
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
            return Finished { id, message: String::new(), folders: vec![], arrived: vec![], moved: vec![], receipts: vec![], ended: false };
        };
        let problems = Mutex::new(Vec::new());
        let staging = file_jobs::Staging::default();
        let control = TransferControl {
            staging: Some(&staging),
            pause: Some(&paused),
            verify,
            progress: Some(&progress),
            problems: Some(&problems),
            ..TransferControl::new(&cancel)
        };
        let mut outcome = Finished {
            id,
            message: String::new(),
            folders: folder.iter().cloned().collect(),
            arrived: vec![],
            moved: vec![],
            receipts: vec![],
            ended: true,
        };
        if kind.unpacks() {
            let switches = Switches { cancel: cancel.clone(), pause: paused.clone(), progress: progress.clone() };
            self.unpack(id, kind, items, folder.as_deref(), policy, &control, &switches, &problems, &mut outcome);
            return outcome;
        }
        let mut sources = HashSet::new();
        if kind != Kind::Copy {
            sources.extend(items.iter().filter_map(|item| item.source.parent().map(Path::to_owned)));
        }
        outcome.folders.extend(sources);
        if kind == Kind::Recycle {
            self.recycle(id, items, &control, &problems);
            self.close(id, &problems, &mut outcome);
            return outcome;
        }
        let transfer = if kind == Kind::Copy { Transfer::Copy } else { Transfer::Move };
        if policy.is_none() {
            let taken = items.iter().filter(|item| conflicts(item, folder.as_deref(), &control)).count();
            if taken > 0 && !cancel.load(Ordering::Acquire) {
                self.edit(id, |job| {
                    job.items = items;
                    job.conflicts = taken;
                    job.phase = Phase::Asking;
                });
                outcome.ended = false;
                outcome.message = TAKEN.into();
                return outcome;
            }
        }
        if let Err(error) = self.prepare(id, kind, &items, folder.as_deref(), &control) {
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
            let result = if beside && transfer == Transfer::Move {
                Ok(None)
            } else {
                let conflict = if beside { Conflict::KeepBoth } else { policy.unwrap_or(Conflict::Skip) };
                file_jobs::transfer_with_options(&item.source, &target, transfer, conflict, &control)
            };
            match result {
                Ok(Some((place, receipt))) => {
                    outcome.receipts.extend(receipt);
                    if transfer == Transfer::Move && item.source.symlink_metadata().is_err() {
                        outcome.moved.push((item.source, place.clone()));
                    }
                    if Some(&target) == folder.as_ref() {
                        outcome.arrived.push(place);
                    }
                    self.edit(id, |job| job.done += 1);
                }
                Ok(None) => {
                    self.edit(id, |job| job.skipped += 1);
                }
                Err(error) => {
                    let lost = file_jobs::drive_lost(&error);
                    if lost || cancel.load(Ordering::Acquire) {
                        self.edit(id, |job| {
                            job.items = std::iter::once(item).chain(waiting).collect();
                            if lost {
                                job.message = format!("Stopped. The drive is full or unavailable · {error:#}");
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
                job.title = title(kind, &items, folder);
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
        let mut needed = std::collections::HashMap::<Option<u32>, (PathBuf, u64)>::new();
        for item in items {
            let place = place_of(&item);
            if control.stopped() {
                plans.push((item, place, None));
                continue;
            }
            match unpack::forecast(&item.source, shape.map(|shape| (place.as_path(), shape)), switches) {
                Ok(forecast) => {
                    work += forecast.work;
                    taken += forecast.taken;
                    let volume = shape.and_then(|_| file_jobs::volume_of(&place));
                    needed.entry(volume).or_insert((place.clone(), 0)).1 += forecast.needed.unwrap_or(0);
                    plans.push((item, place, forecast.needed));
                }
                Err(_) if canceled() => plans.push((item, place, None)),
                Err(error) => failed(&item, &place, &error),
            }
        }
        let back = |plans: Vec<(Item, PathBuf, Option<u64>)>| plans.into_iter().map(|(item, ..)| item).collect::<Vec<_>>();
        if policy.is_none() && taken > 0 && !canceled() {
            self.edit(id, |job| {
                job.problems.append(&mut problems.lock().unwrap());
                job.items = back(plans);
                job.conflicts = taken;
                job.phase = Phase::Asking;
            });
            outcome.ended = false;
            outcome.message = TAKEN.into();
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
        while let Some((item, place, size)) = plans.next() {
            if control.stopped() {
                self.edit(id, |job| job.items = std::iter::once(item).chain(back(plans.collect())).collect());
                break;
            }
            let result = match shape {
                Some(shape) => unpack::unpack(&item.source, &place, shape, size, switches),
                None => Ok(unpack::test(&item.source, size, switches)),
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
                        job.message = format!("Stopped. The drive is full or unavailable · {error:#}");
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
            outcome.message = TAKEN.into();
            return;
        }
        drop(undecided);
        self.edit(id, |job| job.skipped += placed.skipped);
        self.close(id, problems, outcome);
    }

    fn prepare(&self, id: i32, kind: Kind, items: &[Item], folder: Option<&Path>, control: &TransferControl<'_>) -> anyhow::Result<()> {
        let place = items.iter().find_map(|item| item.folder.as_deref()).or(folder);
        let volume = place.and_then(file_jobs::volume_of);
        // A move on the same drive only changes names, whatever the size.
        let data: Vec<_> = items
            .iter()
            .filter(|item| {
                kind == Kind::Copy
                    || item.source.parent().and_then(file_jobs::volume_of).is_none_or(|from| Some(from) != volume)
            })
            .map(|item| item.source.clone())
            .collect();
        let (_, bytes) = file_jobs::measure(&data, control)?;
        self.edit(id, |job| {
            job.bytes = bytes;
            job.verify |= kind == Kind::Move && bytes > 0;
        });
        if let Some(free) = place.and_then(file_jobs::free_space) {
            ensure!(
                bytes <= free,
                "Not enough space. This needs {} and the drive has {} free",
                crate::format_bytes(bytes),
                crate::format_bytes(free)
            );
        }
        Ok(())
    }

    fn recycle(&self, id: i32, items: Vec<Item>, control: &TransferControl<'_>, problems: &Mutex<Vec<Problem>>) {
        self.edit(id, |job| job.phase = Phase::Running);
        let paths: Vec<_> = items.into_iter().map(|item| item.source).collect();
        let mut handled = HashSet::new();
        file_jobs::recycle_many(&paths, control, |path, result| {
            handled.insert(path.to_owned());
            if let Err(error) = &result {
                problems.lock().unwrap().push(Problem {
                    source: path.to_owned(),
                    folder: path.parent().unwrap_or(path).to_owned(),
                    reason: format!("{error:#}"),
                    retry: true,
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
    }

    fn close(&self, id: i32, problems: &Mutex<Vec<Problem>>, outcome: &mut Finished) {
        let undoable = outcome.receipts.len();
        let found = std::mem::take(&mut *problems.lock().unwrap());
        let cut = self.edit(id, |job| {
            job.problems.extend(found);
            job.left = job.items.len();
            job.speed = 0.;
            let failed = job.problems.len();
            job.phase = if job.cancel.load(Ordering::Acquire) && job.left > 0 {
                Phase::Canceled
            } else if job.left > 0 || failed > 0 {
                Phase::Problems
            } else {
                Phase::Done
            };
            let stopped = std::mem::take(&mut job.message);
            let files = job.progress.files.load(Ordering::Relaxed);
            let plural = |count: u64, one: &str| format!("{count} {one}{}", if count == 1 { "" } else { "s" });
            let mut parts = match job.kind {
                Kind::Recycle => vec![format!("{} sent to the Windows Recycle Bin", job.done)],
                Kind::Extract(_) => vec![format!("{} extracted", plural(files, "file"))],
                Kind::Test if job.phase == Phase::Done => vec![format!("No problems found in {}", plural(files, "file"))],
                Kind::Test => vec![format!("{} right", plural(files, "file"))],
                _ => vec![format!("{} completed", job.done), format!("{} skipped", job.skipped), format!("{failed} failed")],
            };
            if job.kind.unpacks() {
                if job.phase == Phase::Canceled {
                    parts.clear();
                }
                if job.skipped > 0 {
                    parts.push(format!("{} left out, because the name is taken", job.skipped));
                }
                if failed > 0 {
                    parts.push(plural(failed as u64, "problem"));
                }
            }
            if job.kind == Kind::Recycle && failed > 0 {
                parts.push(format!("{failed} failed"));
            }
            if job.left > 0 {
                parts.push(match job.kind {
                    Kind::Extract(_) => format!("{} not extracted", plural(job.left as u64, "archive")),
                    Kind::Test => format!("{} not tested", plural(job.left as u64, "archive")),
                    _ => format!("{} not started", job.left),
                });
            }
            if undoable > 0 && undoable < job.done && !job.kind.unpacks() {
                parts.push(format!("{undoable} can be undone"));
            }
            if !stopped.is_empty() {
                parts.insert(0, stopped);
            } else if job.phase == Phase::Canceled {
                parts.insert(0, "Canceled".into());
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
    if control.stopped() {
        return false;
    }
    let Some((folder, name)) = item.folder.as_deref().or(folder).zip(item.source.file_name()) else {
        return false;
    };
    folder.join(name).symlink_metadata().is_ok()
        && !item.source.parent().is_some_and(|parent| super::clipboard::same_folder(parent, folder))
}

const TAKEN: &str = "Some names are already in use. Choose what to do in Transfers";

fn title(kind: Kind, items: &[Item], folder: Option<&Path>) -> String {
    let what = match items {
        [item] => item.source.file_name().unwrap_or(item.source.as_os_str()).to_string_lossy().into_owned(),
        _ => format!("{} items", items.len()),
    };
    let place = folder.map(|folder| folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy().into_owned());
    match (kind, place) {
        (Kind::Copy, Some(place)) => format!("Copy {what} to {place}"),
        (Kind::Move, Some(place)) => format!("Move {what} to {place}"),
        (Kind::Extract(_), Some(place)) => format!("Extract {what} to {place}"),
        (Kind::Extract(_), None) => format!("Extract {what}"),
        (Kind::Test, _) => format!("Test {what}"),
        _ => format!("Move {what} to the Recycle Bin"),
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
            let request = Request { kind, paths, folder: Some(folder.into()), policy, verify: false, cut: None, hold: None };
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
