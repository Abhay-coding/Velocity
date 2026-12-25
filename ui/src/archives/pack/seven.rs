//! Writes 7z archives. Similar files share a block, which makes many small files much smaller.
//!
//! Each thread packs a block of its own. Only a file that is larger than a block is cut into pieces.
use std::{
    io::{BufWriter, Seek, SeekFrom},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::sync_channel,
        Arc, Condvar, Mutex,
    },
    time::SystemTime,
};

use anyhow::{anyhow, ensure, Result};
use sevenz_rust2::{
    encoder_options::{AesEncoderOptions, Lzma2Options},
    prepare_block, ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, PreparedBlock, SourceReader,
};

use super::{ahead::Ahead, cores, packed_already, shrinks, volumes::Volumes, Effort, Expected, Feed, Plan, Reading, Recipe, Source};
use crate::{
    archives::{engines::spare_memory, unpack::Switches},
    file_jobs::{self, Problem},
};

/// Smaller files are not worth a look inside.
const PROBE_FROM: u64 = 1 << 20;
const MOST_IN_BLOCK: usize = 2000;
const MB: u64 = 1 << 20;
/// Packed data of larger files is not held in memory. They are packed one at a time, by all threads.
const MOST_HELD: u64 = 128 * MB;
/// All threads together stay below this, and below a quarter of the free memory.
const MOST_MEMORY: u64 = 1024 * MB;
/// Machine code gets smaller when its jumps are rewritten first.
const PROGRAMS: [&str; 9] = ["ax", "cpl", "dll", "drv", "exe", "node", "ocx", "pyd", "sys"];

/// What the packing itself may use.
struct Strength {
    level: u32,
    dictionary: u64,
    /// One file is reached by unpacking its block up to there, so blocks have a limit.
    block: u64,
    /// Memory that one thread needs beside the data, as a multiple of the dictionary.
    tables: u64,
}

fn strength(effort: Effort) -> Strength {
    match effort {
        Effort::Fast => Strength { level: 1, dictionary: MB, block: 16 * MB, tables: 8 },
        Effort::Balanced => Strength { level: 5, dictionary: 4 * MB, block: 16 * MB, tables: 12 },
        Effort::Smallest => Strength { level: 7, dictionary: 16 * MB, block: 64 * MB, tables: 12 },
    }
}

impl Strength {
    /// Large files are cut into pieces of this size.
    fn piece(&self) -> u64 {
        (self.block / 2).max(self.dictionary)
    }

    /// As many threads as fit into the memory. `data` is what each one holds beside its tables.
    fn threads(&self, data: u64) -> usize {
        let room = (spare_memory() / 2).min(MOST_MEMORY);
        ((room / (self.dictionary * self.tables + data)) as usize).clamp(1, cores())
    }
}

/// How the files of one block are packed.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Kind {
    Plain,
    Program,
    /// They get no smaller.
    Packed,
}

fn entry(source: &Source) -> ArchiveEntry {
    let mut entry = if source.folder { ArchiveEntry::new_directory(&source.name) } else { ArchiveEntry::new_file(&source.name) };
    if let Some(modified) = source.modified.filter(|time| *time > SystemTime::UNIX_EPOCH).and_then(|time| time.try_into().ok()) {
        entry.has_last_modified_date = true;
        entry.last_modified_date = modified;
    }
    entry.has_windows_attributes = true;
    entry.windows_attributes = source.attributes | if source.folder { 0x10 } else { 0 };
    entry
}

pub(super) fn write(mut plan: Plan, recipe: &Recipe, switches: &Switches, output: &mut BufWriter<Volumes>, problems: &mut Vec<Problem>) -> Result<Expected> {
    let strength = strength(recipe.effort);
    let mut writer = ArchiveWriter::new(&mut *output)?;
    let locked = !recipe.secret.is_empty();
    writer.set_encrypt_header(locked && recipe.hide_names);
    let lock = locked.then(|| AesEncoderOptions::new(recipe.secret.seven()));
    // `threads` share one file when there is more than one.
    let methods = |kind: Kind, threads: usize| {
        let mut methods: Vec<EncoderConfiguration> = lock.iter().cloned().map(Into::into).collect();
        if kind == Kind::Packed {
            methods.push(EncoderConfiguration::new(EncoderMethod::COPY));
            return methods;
        }
        let mut options = if threads > 1 {
            Lzma2Options::from_level_mt(strength.level, threads as u32, strength.piece())
        } else {
            Lzma2Options::from_level(strength.level)
        };
        options.set_dictionary_size(strength.dictionary as u32);
        options.set_cancellation(switches.cancel.clone());
        methods.push(options.into());
        if kind == Kind::Program {
            methods.push(EncoderConfiguration::new(EncoderMethod::BCJ_X86_FILTER));
        }
        methods
    };
    let mut expected = Expected::default();
    // Folders and empty files are only names.
    for source in plan.sources.iter().filter(|source| source.folder || source.size == 0) {
        writer.push_archive_entry(entry(source), None::<std::fs::File>)?;
        expected.entries += 1;
        expected.files += u64::from(!source.folder);
    }
    plan.sources.retain(|source| !source.folder && source.size > 0);
    // Files of one kind belong together. The order in a folder stays within each kind.
    let ext = |source: &Source| source.name.rsplit('/').next().and_then(|name| name.rsplit_once('.')).map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default();
    plan.sources.sort_by_cached_key(ext);
    let mut kinds = [(Kind::Plain, vec![]), (Kind::Program, vec![]), (Kind::Packed, vec![])];
    for source in plan.sources {
        ensure!(!switches.halted(), "Canceled");
        let ready = packed_already(&source.name)
            || (source.size >= PROBE_FROM && file_jobs::source_file(&source.path()).is_ok_and(|file| matches!(shrinks(&file, source.size), Ok(false))));
        let program = PROGRAMS.contains(&ext(&source).as_str());
        kinds[if ready { 2 } else { usize::from(program) }].1.push(source);
    }
    let (mut groups, mut single) = (Vec::new(), Vec::new());
    for (kind, sources) in kinds {
        let mut group = Vec::new();
        let mut size = 0;
        for source in sources {
            if kind != Kind::Packed && source.size > strength.block {
                let list = if source.size > MOST_HELD { &mut single } else { &mut groups };
                list.push((kind, vec![source]));
                continue;
            }
            if !group.is_empty() && (size + source.size > strength.block || group.len() >= MOST_IN_BLOCK) {
                groups.push((kind, std::mem::take(&mut group)));
                size = 0;
            }
            size += source.size;
            group.push(source);
        }
        // Nothing is gained by holding data in memory that is only copied.
        if kind == Kind::Packed {
            single.extend(groups.extract_if(.., |(kind, _)| *kind == Kind::Packed));
            single.push((kind, group));
        } else {
            groups.push((kind, group));
        }
    }
    groups.retain(|(_, group)| !group.is_empty());
    let size = |group: &[Source]| group.iter().map(|source| source.size).sum::<u64>();
    // The largest go first, so no thread has to wait for them at the end.
    groups.sort_by_cached_key(|(_, group)| std::cmp::Reverse(size(group)));
    let threads = strength.threads(strength.block);

    let free = Free { threads: Mutex::new(threads), changed: Condvar::new() };
    let groups: Vec<_> = groups
        .into_iter()
        .map(|(kind, group)| {
            let size = size(&group);
            let share = if size > strength.block { (size.div_ceil(strength.piece()) as usize).min(threads) } else { 1 };
            (share, kind, Mutex::new(group))
        })
        .collect();
    let next = AtomicUsize::new(0);
    let over = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| -> Result<()> {
        let (done, ready) = sync_channel::<Result<Packed>>(1);
        for _ in 0..threads.min(groups.len()) {
            let (done, next, groups, free, over, methods) = (done.clone(), &next, &groups, &free, &over, &methods);
            scope.spawn(move || {
                while let Some((share, kind, group)) = groups.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let taken = free.take(*share);
                    let methods = Arc::new(methods(*kind, taken.1));
                    let group = std::mem::take(&mut *group.lock().unwrap());
                    let mut problems = Vec::new();
                    let packed = pack(group, threads, switches, over, &mut problems, |entries, readers| prepare_block(methods.clone(), entries, readers))
                        .map(|block| Packed { block, problems });
                    drop(taken);
                    if done.send(packed).is_err() {
                        return;
                    }
                }
            });
        }
        drop(done);
        // Leaving early drops the receiver, and `over` stops the files that are still being read.
        let result = ready.into_iter().try_for_each(|packed| {
            let mut packed: Packed = packed?;
            problems.append(&mut packed.problems);
            if let Some((block, files, bytes)) = packed.block {
                writer.push_prepared_block(block)?;
                expected.entries += files;
                expected.files += files as u64;
                expected.bytes += bytes;
            }
            Ok(())
        });
        over.store(true, Ordering::Relaxed);
        result
    })?;
    ensure!(!switches.stopped(), "Canceled");
    let over = Arc::new(AtomicBool::new(false));
    // A piece waits before it is packed and after, so it counts twice.
    let threads = strength.threads(2 * strength.piece());
    for (kind, group) in single {
        writer.set_content_methods(methods(kind, threads));
        let done = pack(group, 1, switches, &over, problems, |entries, readers| writer.push_archive_entries(entries, readers).map(drop))?;
        if let Some(((), files, bytes)) = done {
            expected.entries += files;
            expected.files += files as u64;
            expected.bytes += bytes;
        }
    }
    writer.finish()?;
    let end = output.stream_position()?;
    let end = end.max(output.seek(SeekFrom::End(0))?);
    output.get_mut().cut(end);
    Ok(expected)
}

/// Threads that have nothing to do.
struct Free {
    threads: Mutex<usize>,
    changed: Condvar,
}

struct Taken<'a>(&'a Free, usize);

impl Free {
    /// At least half of what is wanted, so a large file need not wait for another one.
    fn take(&self, share: usize) -> Taken<'_> {
        let mut threads = self.threads.lock().unwrap();
        while *threads < share.div_ceil(2) {
            threads = self.changed.wait(threads).unwrap();
        }
        let share = share.min(*threads);
        *threads -= share;
        Taken(self, share)
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        *self.0.threads.lock().unwrap() += self.1;
        self.0.changed.notify_all();
    }
}

/// One finished block with the number of its files and their size, and what had to be left out.
struct Packed {
    block: Option<(PreparedBlock, usize, u64)>,
    problems: Vec<Problem>,
}

/// Packs one block. A file that cannot be read is taken out and the others are packed again.
fn pack<T>(
    mut group: Vec<Source>,
    share: usize,
    switches: &Switches,
    over: &Arc<AtomicBool>,
    problems: &mut Vec<Problem>,
    mut encode: impl FnMut(Vec<ArchiveEntry>, Vec<SourceReader<Feed>>) -> std::result::Result<T, sevenz_rust2::Error>,
) -> Result<Option<(T, usize, u64)>> {
    let mut drop_out = |source: &Source, reason: String| {
        let path = source.path();
        problems.push(Problem { folder: path.parent().unwrap_or(&path).into(), source: path, reason, retry: false });
        switches.progress.copied.fetch_add(source.size, Ordering::Relaxed);
    };
    while !group.is_empty() {
        let ahead = Ahead::shared(group.iter().map(|source| (source.path(), source.size)).collect(), share);
        let reading = Rc::new(Reading { ahead: Some(ahead), over: over.clone(), ..Reading::default() });
        let readers = group.iter().enumerate().map(|(number, source)| SourceReader::new(Feed::new(source, number, None, switches, &reading))).collect();
        let error = match encode(group.iter().map(entry).collect(), readers) {
            Ok(done) => return Ok(Some((done, group.len(), reading.count.get()))),
            Err(error) => error,
        };
        ensure!(!switches.stopped() && !over.load(Ordering::Relaxed), "Canceled");
        let Some((number, reason)) = reading.failed.take() else { return Err(anyhow!("{error}")) };
        switches.progress.copied.fetch_sub(reading.count.get(), Ordering::Relaxed);
        drop_out(&group.remove(number), reason);
        // One file in use is seldom alone. Look at the rest before all of it is packed again.
        group.retain(|source| match file_jobs::source_file(&source.path()) {
            Ok(_) => true,
            Err(error) => {
                drop_out(source, format!("{error:#}"));
                false
            }
        });
    }
    Ok(None)
}
