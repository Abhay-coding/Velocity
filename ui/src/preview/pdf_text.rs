//! Reads the words of PDFs with the text reader that comes with Windows.
//!
//! PDFs are untrusted, so a helper process opens them. One helper reads many
//! files, and a file that crashes or stalls it only costs that file.
use std::{
    io::{self, BufReader, Read, Write},
    path::Path,
    process::{ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use windows::{
    core::{Interface, GUID, HSTRING, PWSTR},
    Win32::{
        Storage::IndexServer::{
            IFilter, CHUNK_TEXT, FILTER_S_LAST_TEXT, IFILTER_INIT_CANON_PARAGRAPHS, IFILTER_INIT_CANON_SPACES, STAT_CHUNK,
        },
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, STGM_READ, STGM_SHARE_DENY_NONE},
        UI::Shell::{PropertiesSystem::IInitializeWithStream, SHCreateStreamOnFileEx},
    },
};

use super::worker::Process;

/// The reader inside Windows.Data.Pdf.dll, never whatever PDFs are registered to.
const WINDOWS_READER: GUID = GUID::from_u128(0x6c337b26_3e38_4f98_813b_fba18bab64f5);
/// Text kept from one PDF, in bytes.
const MOST: usize = 2_000_000;
/// Starts every page after the first.
pub(crate) const PAGE: char = '\x0c';
const FAILED: u32 = u32::MAX;

struct Running {
    input: ChildStdin,
    answers: Receiver<Option<String>>,
    _process: Process,
}

/// Starts its helper with the first PDF and closes it when dropped.
pub(crate) struct PdfText {
    limit: Duration,
    running: Option<Running>,
}

impl PdfText {
    /// A PDF that takes longer than `limit` gives the text read until then.
    pub fn new(limit: Duration) -> Self {
        Self { limit, running: None }
    }

    pub fn read(&mut self, path: &Path) -> Result<String> {
        let name = path.to_str().context("Unusual file name")?;
        if self.running.is_none() { self.running = Some(self.start()?); }
        let running = self.running.as_mut().unwrap();
        let mut request = (name.len() as u32).to_le_bytes().to_vec();
        request.extend(name.as_bytes());
        let sent = running.input.write_all(&request).and_then(|()| running.input.flush());
        match sent.ok().and_then(|()| running.answers.recv_timeout(self.limit + Duration::from_secs(2)).ok()) {
            Some(answer) => answer.context("Windows could not read this PDF"),
            None => {
                self.running = None;
                bail!("The PDF reader stopped")
            }
        }
    }

    fn start(&self) -> io::Result<Running> {
        let mut process = Process::start(
            Command::new(super::program()?)
                .args(["--preview-worker", "text", &self.limit.as_millis().to_string()])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
        )?;
        let input = process.child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let output = process.child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let (send, answers) = mpsc::channel();
        std::thread::spawn(move || {
            let mut output = BufReader::new(output);
            while let Ok(answer) = receive(&mut output) {
                if send.send(answer).is_err() { break; }
            }
        });
        Ok(Running { input, answers, _process: process })
    }
}

fn number(input: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn body(input: &mut impl Read, length: u32) -> io::Result<String> {
    // Neither side of the pipe trusts the length.
    if length as usize > MOST + 4 { return Err(io::ErrorKind::InvalidData.into()); }
    let mut bytes = vec![0; length as usize];
    input.read_exact(&mut bytes)?;
    String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData.into())
}

fn receive(input: &mut impl Read) -> io::Result<Option<String>> {
    match number(input)? {
        FAILED => Ok(None),
        length => body(input, length).map(Some),
    }
}

/// Runs inside the helper process until the app closes the pipe.
pub(super) fn serve(limit: &str) -> Result<()> {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS};
    let limit = Duration::from_millis(limit.parse()?);
    unsafe {
        SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
        windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED)?;
    }
    let (mut input, mut output) = (io::stdin().lock(), io::stdout().lock());
    while let Ok(length) = number(&mut input) {
        let path = body(&mut input, length)?;
        match text(Path::new(&path), limit) {
            Ok(text) => {
                output.write_all(&(text.len() as u32).to_le_bytes())?;
                output.write_all(text.as_bytes())?;
            }
            Err(_) => output.write_all(&FAILED.to_le_bytes())?,
        }
        output.flush()?;
    }
    Ok(())
}

fn text(path: &Path, limit: Duration) -> Result<String> {
    let started = Instant::now();
    let mut text = String::new();
    let mut pages = 0;
    unsafe {
        let stream = SHCreateStreamOnFileEx(&HSTRING::from(path.as_os_str()), (STGM_READ | STGM_SHARE_DENY_NONE).0, 0, false, None)?;
        let filter: IFilter = CoCreateInstance(&WINDOWS_READER, None, CLSCTX_INPROC_SERVER)?;
        filter.cast::<IInitializeWithStream>()?.Initialize(&stream, STGM_READ.0)?;
        let mut flags = 0;
        let ready = filter.Init((IFILTER_INIT_CANON_PARAGRAPHS.0 | IFILTER_INIT_CANON_SPACES.0) as u32, &[], &mut flags);
        ensure!(ready >= 0, "Windows cannot read this PDF: {ready:#x}");
        let mut buffer = vec![0_u16; 16 * 1024];
        while text.len() < MOST && started.elapsed() < limit {
            let mut chunk = STAT_CHUNK::default();
            let next = filter.GetChunk(&mut chunk);
            if next < 0 { break; }
            // The other chunks are properties, such as the author.
            if chunk.flags != CHUNK_TEXT { continue; }
            if pages > 0 { text.push(PAGE); }
            pages += 1;
            let mut page = String::new();
            while page.len() < MOST {
                let mut length = buffer.len() as u32;
                let got = filter.GetText(&mut length, PWSTR(buffer.as_mut_ptr()));
                if got < 0 { break; }
                page.push_str(&String::from_utf16_lossy(&buffer[..(length as usize).min(buffer.len())]));
                if got == FILTER_S_LAST_TEXT.0 { break; }
            }
            // A page arrives as one line. Sentences are easier to show and compare.
            let mut length = 0;
            for ch in page.chars() {
                let ends = ch == '\n' || ch == ' ' && length > 20 && text.ends_with(['.', '!', '?']);
                text.push(if ends { '\n' } else if ch == PAGE { ' ' } else { ch });
                length = if ends { 0 } else { length + 1 };
            }
            text.push('\n');
        }
    }
    while text.len() > MOST { text.pop(); }
    Ok(text)
}
