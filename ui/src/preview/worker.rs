//! Starts helper processes that open untrusted files away from the app.
use std::{
    io::{self, BufReader, Read, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    ptr::null,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    },
};

use super::Pixels;

const MEMORY: usize = 1024 * 1024 * 1024;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Largest page bitmap a worker may return, in pixels.
pub(super) const PAGE_PIXELS: u32 = 16_000_000;
const MAX_PAGES: u32 = 20_000;
const MESSAGE: u32 = 400;

/// The worker cannot start programs, is limited in memory, and closes with the app.
struct Job(HANDLE);
unsafe impl Send for Job {}

impl Job {
    fn around(child: &Child) -> io::Result<Self> {
        unsafe {
            let job = CreateJobObjectW(null(), null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Self(job);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_PROCESS_MEMORY
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            limits.BasicLimitInformation.ActiveProcessLimit = 1;
            limits.ProcessMemoryLimit = MEMORY;
            if SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ) == 0
                || AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

pub(super) struct Process {
    pub child: Child,
    _job: Job,
}

impl Process {
    pub fn start(command: &mut Command) -> io::Result<Self> {
        let mut child = command.creation_flags(CREATE_NO_WINDOW).stderr(Stdio::null()).spawn()?;
        match Job::around(&child) {
            Ok(job) => Ok(Self { child, _job: job }),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) enum Reply {
    /// Page sizes in device independent pixels.
    Sizes(Vec<(f32, f32)>),
    Page(u32, Pixels),
    Failed(String),
}

/// One open document. Pages are rendered on request until this is dropped.
pub(super) struct Pages {
    process: Process,
    input: ChildStdin,
    replies: Receiver<Reply>,
    // The worker is stopped before this directory is removed.
    _snapshot: tempfile::TempDir,
}

impl Pages {
    pub fn open(path: &Path, cancelled: &AtomicBool) -> io::Result<Self> {
        let snapshot = tempfile::Builder::new().prefix("velocity-preview-").tempdir()?;
        let copy = snapshot.path().join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
        snapshot_document(path, &copy, cancelled)?;
        let mut process = Process::start(
            Command::new(super::program()?)
                .args(["--preview-worker", "pages"])
                .arg(&copy)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
        )?;
        let input = process.child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let output = process.child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let (send, replies) = mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            let mut output = BufReader::new(output);
            while let Ok(reply) = read_reply(&mut output) {
                if send.send(reply).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self { process, input, replies, _snapshot: snapshot })
    }

    /// Waits for a reply. Returns nothing when cancelled, late or crashed.
    pub fn wait(&self, limit: Duration, cancelled: &AtomicBool) -> Option<Reply> {
        let deadline = Instant::now() + limit;
        while !cancelled.load(Ordering::Acquire) && Instant::now() < deadline {
            match self.replies.recv_timeout(Duration::from_millis(15)) {
                Ok(reply) => return Some(reply),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
        None
    }

    pub fn render(&mut self, page: u32, width: u32, cancelled: &AtomicBool) -> Option<Pixels> {
        let mut request = page.to_le_bytes().to_vec();
        request.extend(width.to_le_bytes());
        self.input.write_all(&request).ok()?;
        self.input.flush().ok()?;
        match self.wait(Duration::from_secs(8), cancelled)? {
            Reply::Page(number, pixels) if number == page => Some(pixels),
            _ => None,
        }
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.process.child.try_wait(), Ok(None))
    }
}

fn snapshot_document(path: &Path, copy: &Path, cancelled: &AtomicBool) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let _parents = crate::file_jobs::pin_folders(parent).map_err(io::Error::other)?;
    let mut source = crate::file_jobs::source_file(path).map_err(io::Error::other)?;
    let mut output = std::fs::File::create(copy)?;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        let read = source.read(&mut buffer)?;
        if read == 0 {
            return Ok(());
        }
        output.write_all(&buffer[..read])?;
    }
}

fn number(input: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

/// The worker handles untrusted input, so its answers are checked too.
fn read_reply(input: &mut BufReader<ChildStdout>) -> io::Result<Reply> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    match number(input)? {
        0 => {
            let count = number(input)?;
            if count == 0 || count > MAX_PAGES {
                return Err(invalid());
            }
            let mut sizes = Vec::with_capacity(count as usize);
            for _ in 0..count {
                let size = (f32::from_bits(number(input)?), f32::from_bits(number(input)?));
                if ![size.0, size.1].iter().all(|side| side.is_finite() && (1. ..=50_000.).contains(side)) {
                    return Err(invalid());
                }
                sizes.push(size);
            }
            Ok(Reply::Sizes(sizes))
        }
        1 => {
            let (page, width, height) = (number(input)?, number(input)?, number(input)?);
            if width == 0 || height == 0 || width.checked_mul(height).is_none_or(|area| area > PAGE_PIXELS) {
                return Err(invalid());
            }
            let mut pixels = Pixels::new(width, height);
            input.read_exact(pixels.make_mut_bytes())?;
            Ok(Reply::Page(page, pixels))
        }
        2 => {
            let length = number(input)?;
            if length > MESSAGE {
                return Err(invalid());
            }
            let mut text = vec![0; length as usize];
            input.read_exact(&mut text)?;
            Ok(Reply::Failed(String::from_utf8_lossy(&text).into_owned()))
        }
        _ => Err(invalid()),
    }
}

fn write_failure(output: &mut impl Write, error: &anyhow::Error) -> io::Result<()> {
    let text = error.to_string();
    let text = &text.as_bytes()[..text.len().min(MESSAGE as usize)];
    output.write_all(&2u32.to_le_bytes())?;
    output.write_all(&(text.len() as u32).to_le_bytes())?;
    output.write_all(text)
}

/// Runs inside the helper process.
pub(super) fn serve(
    sizes: anyhow::Result<Vec<(f32, f32)>>,
    mut render: impl FnMut(u32, u32) -> anyhow::Result<(u32, u32, Vec<u8>)>,
) -> anyhow::Result<()> {
    let mut output = io::BufWriter::with_capacity(256 * 1024, io::stdout().lock());
    let sizes = match sizes {
        Ok(sizes) => sizes,
        Err(error) => {
            write_failure(&mut output, &error)?;
            output.flush()?;
            return Ok(());
        }
    };
    output.write_all(&0u32.to_le_bytes())?;
    output.write_all(&(sizes.len() as u32).to_le_bytes())?;
    for (width, height) in &sizes {
        output.write_all(&width.to_le_bytes())?;
        output.write_all(&height.to_le_bytes())?;
    }
    output.flush()?;
    let mut input = io::stdin().lock();
    while let (Ok(page), Ok(width)) = (number(&mut input), number(&mut input)) {
        let Some(size) = sizes.get(page as usize) else { continue };
        let ratio = f64::from(size.1) / f64::from(size.0);
        let limit = (f64::from(PAGE_PIXELS - 100_000) / ratio).sqrt() as u32;
        match render(page, width.clamp(16, limit.max(16))) {
            Ok((width, height, pixels)) => {
                for value in [1, page, width, height] {
                    output.write_all(&value.to_le_bytes())?;
                }
                output.write_all(&pixels)?;
            }
            Err(error) => {
                write_failure(&mut output, &error)?;
            }
        }
        output.flush()?;
    }
    Ok(())
}

#[test]
fn missing_helper_returns_an_error() {
    let dir = tempfile::tempdir().unwrap();
    assert!(Process::start(&mut Command::new(dir.path().join("missing.exe"))).is_err());
}

/// Runs a helper that writes one bounded answer and exits.
pub(super) fn ask(mode: &str, path: &Path, limit: u64, cancelled: &AtomicBool) -> io::Result<Option<Vec<u8>>> {
    let mut process = Process::start(
        Command::new(super::program()?)
            .args(["--preview-worker", mode])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped()),
    )?;
    let output = process.child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let (send, answer) = mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        let read = output.take(limit + 1).read_to_end(&mut bytes);
        let _ = send.send(read.map(|_| bytes));
    })?;
    let deadline = Instant::now() + Duration::from_secs(8);
    while !cancelled.load(Ordering::Acquire) && Instant::now() < deadline {
        match answer.recv_timeout(Duration::from_millis(15)) {
            Ok(bytes) => {
                let bytes = bytes?;
                if bytes.len() as u64 > limit {
                    return Ok(None);
                }
                // EOF can arrive before exit. Keep the original timeout and cancellation.
                while !cancelled.load(Ordering::Acquire) && Instant::now() < deadline {
                    if let Some(status) = process.child.try_wait()? {
                        return Ok(status.success().then_some(bytes));
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(None)
}
