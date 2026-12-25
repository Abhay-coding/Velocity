//! Writes TAR files, compressed with Zstandard by the library that Windows brings.
use std::{
    cell::RefCell,
    io::{self, BufWriter, Read, Write},
    path::PathBuf,
    rc::Rc,
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{ensure, Result};

use super::{ahead::{Ahead, Opened}, cores, volumes::Volumes, Effort, Expected, Feed, Plan, Reading, Recipe, Source};
use crate::{
    archives::{
        engines::spare_memory,
        system_reader::{Packer, Stream},
        unpack::Switches,
    },
    file_jobs::Problem,
};

const BLOCK: usize = 512;
const MOST_IN_HEADER: u64 = 0o7_777_777_777;

/// Counts what goes through and takes its checksum.
struct Counted<W> {
    inner: W,
    length: u64,
    crc: crc32fast::Hasher,
}

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.inner.write_all(bytes)?;
        self.length += bytes.len() as u64;
        self.crc.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn header(name: &str, size: u64, kind: u8, modified: u64) -> [u8; BLOCK] {
    let mut block = [0; BLOCK];
    let mut put = |at: usize, text: &[u8]| block[at..at + text.len()].copy_from_slice(text);
    let name = &name.as_bytes()[..name.len().min(100)];
    put(0, name);
    put(100, if kind == b'5' { b"0000755\0" } else { b"0000644\0" });
    put(108, b"0000000\0");
    put(116, b"0000000\0");
    put(124, format!("{:011o}\0", size.min(MOST_IN_HEADER)).as_bytes());
    put(136, format!("{:011o}\0", modified.min(MOST_IN_HEADER)).as_bytes());
    put(148, b"        ");
    put(156, &[kind]);
    put(257, b"ustar\x0000");
    let sum: u32 = block.iter().map(|&byte| u32::from(byte)).sum();
    block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    block
}

/// One line of the extra header. Its length counts its own digits.
fn line(key: &str, value: &str) -> String {
    let rest = key.len() + value.len() + 3;
    let mut length = rest + 1;
    while length != rest + length.to_string().len() {
        length = rest + length.to_string().len();
    }
    format!("{length} {key}={value}\n")
}

fn announce(output: &mut impl Write, source: &Source, size: u64) -> io::Result<()> {
    let mut name = source.name.clone();
    if source.folder {
        name.push('/');
    }
    let time = source.modified.and_then(|time: SystemTime| time.duration_since(UNIX_EPOCH).ok()).unwrap_or_default();
    let mut extra = String::new();
    if name.len() > 100 || !name.is_ascii() {
        extra += &line("path", &name);
    }
    if size > MOST_IN_HEADER {
        extra += &line("size", &size.to_string());
    }
    if time.subsec_nanos() > 0 {
        extra += &line("mtime", &format!("{}.{:09}", time.as_secs(), time.subsec_nanos()));
    }
    if !extra.is_empty() {
        output.write_all(&header("PaxHeader", extra.len() as u64, b'x', time.as_secs()))?;
        output.write_all(extra.as_bytes())?;
        fill(output, extra.len() as u64)?;
    }
    let plain: String = name.chars().map(|letter| if letter.is_ascii() { letter } else { '_' }).collect();
    output.write_all(&header(&plain, size, if source.folder { b'5' } else { b'0' }, time.as_secs()))
}

/// Data always ends at a whole block.
fn fill(output: &mut impl Write, size: u64) -> io::Result<()> {
    let rest = (size % BLOCK as u64) as usize;
    if rest > 0 { output.write_all(&[0; BLOCK][rest..]) } else { Ok(()) }
}

pub(super) fn write(plan: &Plan, recipe: &Recipe, switches: &Switches, output: &mut BufWriter<Volumes>, problems: &mut Vec<Problem>) -> Result<Expected> {
    ensure!(recipe.secret.is_empty() && recipe.part.is_none(), "This format has no password and no parts");
    // Each thread needs its own memory, and more of it at higher levels.
    let (level, threads) = match recipe.effort {
        Effort::Fast => (3, cores().min(8)),
        Effort::Balanced => (9, cores().min(3)),
        Effort::Smallest => (16, cores().min(8).min((spare_memory() / 2 / (100 << 20)) as usize).max(2)),
    };
    let fault = Rc::new(RefCell::new(None));
    let packer = Packer::new(output, level, threads, fault.clone())?;
    let mut output = Counted { inner: BufWriter::with_capacity(256 * 1024, packer), length: 0, crc: Default::default() };
    let mut expected = Expected::default();
    let result = (|| -> io::Result<()> {
        let filled = |source: &&Source| !source.folder && source.size > 0;
        let ahead = Ahead::new(plan.sources.iter().filter(filled).map(|source| (source.path(), source.size)).collect());
        let mut number = 0;
        for source in &plan.sources {
            if switches.halted() {
                return Err(io::Error::other("Canceled"));
            }
            let opened = filled(&source).then(|| {
                number += 1;
                ahead.take(number - 1)
            });
            if add(&mut output, source, opened, switches, problems)? {
                expected.entries += 1;
                expected.files += u64::from(!source.folder);
            }
        }
        output.write_all(&[0; 2 * BLOCK])?;
        output.flush()
    })();
    if let Some(error) = fault.take() {
        return Err(anyhow::Error::from(error));
    }
    result?;
    expected.whole = Some((output.length, output.crc.finalize()));
    output.inner.into_inner().map_err(|error| error.into_error())?.finish()?;
    if let Some(error) = fault.take() {
        return Err(anyhow::Error::from(error));
    }
    Ok(expected)
}

/// False when the file was left out.
fn add(output: &mut impl Write, source: &Source, opened: Option<Result<Opened>>, switches: &Switches, problems: &mut Vec<Problem>) -> io::Result<bool> {
    let mut note = |reason: String| {
        let path = source.path();
        problems.push(Problem { folder: path.parent().unwrap_or(&path).into(), source: path, reason, retry: false });
    };
    let Some(opened) = opened else {
        announce(output, source, 0)?;
        return Ok(true);
    };
    // The size comes first, so the file stays open and cannot change after this.
    let size = match opened {
        Ok(opened) if opened.size > 0 => {
            let size = opened.size;
            announce(output, source, size)?;
            let reading = Rc::new(Reading::default());
            let mut feed = Feed::new(source, 0, Some(opened), switches, &reading);
            let copied = io::copy(&mut (&mut feed).take(size), &mut Unread(output));
            let written = reading.count.get().min(size);
            match copied {
                Ok(_) => {}
                Err(error) => match reading.failed.take() {
                    Some((_, reason)) => note(format!("Only its first part is in the archive. {reason}")),
                    None => return Err(error),
                },
            }
            // The place in the archive is taken, so what could not be read stays empty.
            io::copy(&mut io::repeat(0).take(size - written), output)?;
            size
        }
        Ok(_) => {
            announce(output, source, 0)?;
            0
        }
        Err(error) => {
            note(format!("{error:#}"));
            switches.progress.copied.fetch_add(source.size, Ordering::Relaxed);
            return Ok(false);
        }
    };
    fill(output, size)?;
    Ok(true)
}

/// Keeps `io::copy` from taking over the buffer of the writer.
struct Unread<'a, W>(&'a mut W);

impl<W: Write> Write for Unread<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Length and checksum of the unpacked TAR.
pub(super) fn whole(parts: &[PathBuf], switches: &Switches) -> Result<(u64, u32)> {
    let mut stream = Stream::raw(parts)?;
    let mut buffer = vec![0; 256 * 1024];
    let (mut length, mut crc) = (0, crc32fast::Hasher::new());
    loop {
        ensure!(!switches.halted(), "Canceled");
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Ok((length, crc.finalize()));
        }
        length += count as u64;
        crc.update(&buffer[..count]);
        switches.progress.checked.fetch_add(count as u64, Ordering::Relaxed);
    }
}
