//! Packs files for a ZIP on all cores.
//!
//! A small file is one piece of work. A large one is cut into blocks that are packed on their own and
//! still make one stream. One thread puts everything in order, and only a few blocks wait at a time.
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::fs::FileExt,
    sync::{
        atomic::Ordering,
        mpsc::{channel, sync_channel, Receiver, Sender, SyncSender},
        Arc, Mutex,
    },
};

use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
use anyhow::{anyhow, bail, ensure, Context, Result};
use flate2::{Compress, Compression, FlushCompress, Status};
use hmac::{Hmac, Mac};
use sha1::Sha1;
use zeroize::Zeroizing;

use super::{cores, packed_already, show, shrinks, Effort, Source};
use crate::{
    archives::{
        unpack::Switches,
        zipfile::{Record, DEFLATED, STORED},
        Secret,
    },
    file_jobs::{self, Problem},
};

const BLOCK: usize = 1 << 20;
/// How far back a packed block can refer to the data before it.
const WINDOW: usize = 32 * 1024;
/// Sizes close to 4 GB could need more room in the header than a small one has.
const WIDE: u64 = 0xF000_0000;
const CHANGED: &str = "It changed while the archive was made";

pub(in crate::archives) struct Zipper<'a> {
    pub switches: &'a Switches,
    pub secret: &'a Secret,
    pub effort: Effort,
}

/// Work for any thread.
enum Task {
    Whole(usize, SyncSender<Result<Whole>>),
    Block { file: Arc<File>, at: u64, length: usize, last: bool, method: u16, done: SyncSender<Result<Block>> },
}

struct Whole {
    record: Record,
    /// The header and the data.
    bytes: Vec<u8>,
}

struct Block {
    bytes: Vec<u8>,
    /// Before packing.
    size: u64,
    crc: crc32fast::Hasher,
}

/// What comes next in the archive.
enum Next {
    Folder(usize),
    Whole(usize, Receiver<Result<Whole>>),
    Large { index: usize, size: u64, method: u16 },
    Block(Receiver<Result<Block>>),
    /// The large file before this is complete.
    End,
    Failed(usize, anyhow::Error),
}

/// Entries with their number in the sources and the place behind their data.
type Written = Vec<(usize, Record, u64)>;

impl Zipper<'_> {
    /// Writes all sources from `start` on.
    pub fn run(&self, sources: &[Source], start: u64, output: &mut (impl Write + Seek), problems: &mut Vec<Problem>) -> Result<Written> {
        let workers = cores();
        let (tasks, work) = channel();
        let work = Mutex::new(work);
        let (order, next) = sync_channel(workers * 2);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| self.work(sources, &work));
            }
            scope.spawn(move || self.hand_out(sources, &tasks, &order));
            self.write(sources, start, next, output, problems)
        })
    }

    fn hand_out(&self, sources: &[Source], tasks: &Sender<Task>, order: &SyncSender<Next>) -> Option<()> {
        for (index, source) in sources.iter().enumerate() {
            if self.switches.halted() {
                return None;
            }
            if source.folder {
                order.send(Next::Folder(index)).ok()?;
            } else if source.size <= BLOCK as u64 {
                let (done, ready) = sync_channel(1);
                order.send(Next::Whole(index, ready)).ok()?;
                tasks.send(Task::Whole(index, done)).ok()?;
            } else {
                match self.open_large(source) {
                    Ok((file, size, method)) => {
                        order.send(Next::Large { index, size, method }).ok()?;
                        self.cut(&Arc::new(file), size, method, tasks, order)?;
                        order.send(Next::End).ok()?;
                    }
                    Err(error) => order.send(Next::Failed(index, error)).ok()?,
                }
            }
        }
        Some(())
    }

    fn open_large(&self, source: &Source) -> Result<(File, u64, u16)> {
        let file = file_jobs::source_file(&source.path())?;
        let size = file.metadata()?.len();
        ensure!(size > 0, CHANGED);
        let method = if packed_already(&source.name) || !shrinks(&file, size)? { STORED } else { DEFLATED };
        Ok((file, size, method))
    }

    fn cut(&self, file: &Arc<File>, size: u64, method: u16, tasks: &Sender<Task>, order: &SyncSender<Next>) -> Option<()> {
        let mut at = 0;
        while at < size {
            if self.switches.halted() {
                return None;
            }
            let length = (size - at).min(BLOCK as u64) as usize;
            let last = at + length as u64 == size;
            let (done, ready) = sync_channel(1);
            order.send(Next::Block(ready)).ok()?;
            tasks.send(Task::Block { file: file.clone(), at, length, last, method, done }).ok()?;
            at += length as u64;
        }
        Some(())
    }

    fn work(&self, sources: &[Source], work: &Mutex<Receiver<Task>>) {
        let level = match self.effort {
            Effort::Fast => 2,
            Effort::Balanced => 6,
            Effort::Smallest => 9,
        };
        let mut packer = Compress::new(Compression::new(level), false);
        let mut buffer = Vec::new();
        loop {
            let Ok(task) = work.lock().unwrap().recv() else { return };
            // After a stop the rest is answered at once, so nobody waits for it.
            let stopped = self.switches.stopped();
            match task {
                Task::Whole(index, done) => {
                    let whole = if stopped { Err(anyhow!("Canceled")) } else { self.whole(&sources[index], &mut packer, &mut buffer) };
                    let _ = done.send(whole);
                }
                Task::Block { file, at, length, last, method, done } => {
                    let block = if stopped { Err(anyhow!("Canceled")) } else { block(&file, at, length, last, method, &mut packer, &mut buffer) };
                    let _ = done.send(block);
                }
            }
        }
    }

    fn whole(&self, source: &Source, packer: &mut Compress, buffer: &mut Vec<u8>) -> Result<Whole> {
        let file = file_jobs::source_file(&source.path())?;
        let size = file.metadata()?.len();
        ensure!(size <= 2 * BLOCK as u64, CHANGED);
        buffer.clear();
        file.take(2 * BLOCK as u64).read_to_end(buffer)?;
        let mut record = Record::new(&source.name, buffer.len() as u64, source.attributes, source.modified);
        record.crc = crc32fast::hash(buffer);
        let mut packed = Vec::new();
        if !buffer.is_empty() && !packed_already(&source.name) {
            packed = deflate(packer, &[], buffer, true)?;
        }
        let smaller = !packed.is_empty() && packed.len() < buffer.len();
        record.method = if smaller { DEFLATED } else { STORED };
        let data = if smaller { &mut packed } else { buffer };
        let mut lock = None;
        if !self.secret.is_empty() && !data.is_empty() {
            let method = record.method;
            record.lock(method);
            lock = Some(Lock::new(self.secret)?);
        }
        record.packed = data.len() as u64 + lock.as_ref().map_or(0, |_| Lock::EXTRA);
        let mut bytes = record.local(false);
        bytes.reserve(record.packed as usize);
        match lock {
            Some(mut lock) => {
                bytes.extend(lock.head);
                lock.close(data);
                bytes.extend_from_slice(data);
                bytes.extend(lock.finish());
            }
            None => bytes.extend_from_slice(data),
        }
        Ok(Whole { record, bytes })
    }

    fn write(&self, sources: &[Source], start: u64, next: Receiver<Next>, output: &mut (impl Write + Seek), problems: &mut Vec<Problem>) -> Result<Written> {
        let mut written: Written = Vec::with_capacity(sources.len());
        let mut at = start;
        let mut large: Option<Large> = None;
        let mut failed = |index: usize, error: anyhow::Error, counted: u64| {
            let source: &Source = &sources[index];
            let path = source.path();
            problems.push(Problem { folder: path.parent().unwrap_or(&path).into(), source: path, reason: format!("{error:#}"), retry: false });
            // Counted, so the progress still reaches its end.
            self.switches.progress.copied.fetch_add(source.size.saturating_sub(counted), Ordering::Relaxed);
        };
        for step in next {
            ensure!(!self.switches.stopped(), "Canceled");
            match step {
                Next::Folder(index) => {
                    let source = &sources[index];
                    let mut record = Record::new(&format!("{}/", source.name), 0, source.attributes | 0x10, source.modified);
                    record.offset = at;
                    let header = record.local(false);
                    output.write_all(&header)?;
                    at += header.len() as u64;
                    written.push((index, record, at));
                }
                Next::Whole(index, ready) => match ready.recv().context("The packer stopped")? {
                    Ok(Whole { mut record, bytes }) => {
                        record.offset = at;
                        output.write_all(&bytes)?;
                        at += bytes.len() as u64;
                        self.switches.progress.copied.fetch_add(sources[index].size, Ordering::Relaxed);
                        *self.switches.progress.current.lock().unwrap() = short(&sources[index].name);
                        written.push((index, record, at));
                    }
                    Err(error) => failed(index, error, 0),
                },
                Next::Large { index, size, method } => {
                    let source = &sources[index];
                    show(&source.path(), self.switches);
                    let mut record = Record::new(&source.name, size, source.attributes, source.modified);
                    (record.offset, record.method) = (at, method);
                    let lock = if self.secret.is_empty() { None } else { Some(Lock::new(self.secret)?) };
                    if lock.is_some() {
                        record.lock(method);
                    }
                    let header = record.local(size >= WIDE);
                    output.write_all(&header)?;
                    let data = at + header.len() as u64;
                    if let Some(lock) = &lock {
                        output.write_all(&lock.head)?;
                    }
                    let packed = lock.as_ref().map_or(0, |lock| lock.head.len() as u64);
                    large = Some(Large { index, record, data, packed, done: 0, crc: Default::default(), lock, failure: None });
                }
                Next::Block(ready) => {
                    let large = large.as_mut().context("A block without a file")?;
                    match ready.recv().context("The packer stopped")? {
                        Ok(mut block) if large.failure.is_none() => {
                            if let Some(lock) = &mut large.lock {
                                lock.close(&mut block.bytes);
                            }
                            output.write_all(&block.bytes)?;
                            large.packed += block.bytes.len() as u64;
                            large.crc.combine(&block.crc);
                            self.switches.progress.copied.fetch_add(block.size, Ordering::Relaxed);
                            large.done += block.size;
                        }
                        Ok(_) => {}
                        Err(error) => {
                            large.failure.get_or_insert(error);
                        }
                    }
                }
                Next::End => {
                    let mut large = large.take().context("An end without a file")?;
                    if let Some(error) = large.failure {
                        // The next file goes over what was written so far.
                        output.seek(SeekFrom::Start(at))?;
                        failed(large.index, error, large.done);
                        continue;
                    }
                    if let Some(lock) = large.lock {
                        let seal = lock.finish();
                        output.write_all(&seal)?;
                        large.packed += seal.len() as u64;
                    } else {
                        large.record.crc = large.crc.finalize();
                    }
                    large.record.packed = large.packed;
                    let end = large.data + large.packed;
                    output.seek(SeekFrom::Start(at))?;
                    output.write_all(&large.record.local(large.record.size >= WIDE))?;
                    output.seek(SeekFrom::Start(end))?;
                    at = end;
                    written.push((large.index, large.record, at));
                }
                Next::Failed(index, error) => failed(index, error, 0),
            }
        }
        ensure!(!self.switches.stopped(), "Canceled");
        Ok(written)
    }
}

fn short(name: &str) -> String {
    name.rsplit('/').next().unwrap_or_default().to_owned()
}

/// The large file that is being written.
struct Large {
    index: usize,
    record: Record,
    /// Where its data starts.
    data: u64,
    packed: u64,
    /// Bytes of the file that were counted.
    done: u64,
    crc: crc32fast::Hasher,
    lock: Option<Lock>,
    failure: Option<anyhow::Error>,
}

fn block(file: &File, at: u64, length: usize, last: bool, method: u16, packer: &mut Compress, buffer: &mut Vec<u8>) -> Result<Block> {
    let before = if method == DEFLATED { WINDOW.min(at as usize) } else { 0 };
    buffer.resize(before + length, 0);
    let mut filled = 0;
    while filled < buffer.len() {
        match file.seek_read(&mut buffer[filled..], at - before as u64 + filled as u64) {
            Ok(0) => bail!(CHANGED),
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    let (before, data) = buffer.split_at(before);
    let mut crc = crc32fast::Hasher::new();
    crc.update(data);
    let bytes = if method == DEFLATED { deflate(packer, before, data, last)? } else { data.to_vec() };
    Ok(Block { bytes, size: length as u64, crc })
}

fn deflate(packer: &mut Compress, before: &[u8], data: &[u8], last: bool) -> Result<Vec<u8>> {
    packer.reset();
    if !before.is_empty() {
        packer.set_dictionary(before)?;
    }
    let mut out = Vec::with_capacity(data.len() + data.len() / 100 + 1024);
    // A flush ends on a whole byte, so the next block can follow directly.
    let flush = if last { FlushCompress::Finish } else { FlushCompress::Sync };
    let start = packer.total_in();
    loop {
        let used = (packer.total_in() - start) as usize;
        let status = packer.compress_vec(&data[used..], &mut out, flush)?;
        let done = if last { status == Status::StreamEnd } else { packer.total_in() - start == data.len() as u64 && out.len() < out.capacity() };
        if done {
            return Ok(out);
        }
        out.reserve(64 * 1024);
    }
}

/// AES-256 the way WinZip, 7-Zip and WinRAR do it in a ZIP.
struct Lock {
    cipher: aes::Aes256,
    seal: Hmac<Sha1>,
    /// A random start for the keys, and two bytes that recognise the password.
    head: [u8; 18],
    count: u128,
    /// Key bytes of the last block that are not used yet.
    left: Vec<u8>,
}

impl Lock {
    /// Everything that is stored beside the data.
    const EXTRA: u64 = 18 + 10;
    const ROUNDS: u32 = 1000;

    fn new(secret: &Secret) -> Result<Self> {
        let mut head = [0; 18];
        getrandom::fill(&mut head[..16]).map_err(|error| anyhow!("Windows gave no random numbers. {error}"))?;
        let mut keys = Zeroizing::new([0; 66]);
        pbkdf2::pbkdf2_hmac::<Sha1>(secret.bytes().unwrap_or_default(), &head[..16], Self::ROUNDS, &mut keys[..]);
        head[16..].copy_from_slice(&keys[64..]);
        let cipher = aes::Aes256::new_from_slice(&keys[..32]).map_err(|_| anyhow!("Wrong key size"))?;
        let seal = <Hmac<Sha1> as hmac::KeyInit>::new_from_slice(&keys[32..64]).map_err(|_| anyhow!("Wrong key size"))?;
        Ok(Self { cipher, seal, head, count: 0, left: vec![] })
    }

    fn close(&mut self, data: &mut [u8]) {
        const AT_ONCE: usize = 64;
        let mix = |data: &mut [u8], key: &[u8]| data.iter_mut().zip(key).for_each(|(byte, key)| *byte ^= key);
        let head = self.left.len().min(data.len());
        let (first, rest) = data.split_at_mut(head);
        mix(first, &self.left);
        self.left.drain(..head);
        for chunk in rest.chunks_mut(16 * AT_ONCE) {
            let mut blocks = [Array::from([0u8; 16]); AT_ONCE];
            let blocks = &mut blocks[..chunk.len().div_ceil(16)];
            for block in blocks.iter_mut() {
                self.count += 1;
                *block = Array::from(self.count.to_le_bytes());
            }
            self.cipher.encrypt_blocks(blocks);
            for (part, block) in chunk.chunks_mut(16).zip(blocks.iter()) {
                mix(part, block);
                self.left.extend(&block[part.len()..]);
            }
        }
        self.seal.update(data);
    }

    fn finish(self) -> [u8; 10] {
        self.seal.finalize().into_bytes()[..10].try_into().unwrap()
    }
}
