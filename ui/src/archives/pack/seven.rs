//! Writes 7z archives. Similar files share a block, which makes many small files much smaller.
use std::{
    io::{BufWriter, Seek, SeekFrom},
    rc::Rc,
    sync::atomic::Ordering,
    time::SystemTime,
};

use anyhow::{anyhow, ensure, Result};
use sevenz_rust2::{
    encoder_options::{AesEncoderOptions, Lzma2Options},
    ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, SourceReader,
};

use super::{ahead::Ahead, cores, packed_already, shrinks, volumes::Volumes, Effort, Expected, Feed, Plan, Reading, Recipe, Source};
use crate::{
    archives::unpack::Switches,
    file_jobs::{self, Problem},
};

/// Smaller files are not worth a look inside.
const PROBE_FROM: u64 = 1 << 20;
const MOST_IN_BLOCK: usize = 2000;

/// What the packing itself may use.
struct Strength {
    level: u32,
    dictionary: u32,
    threads: u32,
    /// Data for one thread at a time.
    chunk: u64,
    /// One file is reached by unpacking its block up to there, so blocks have a limit.
    block: u64,
}

fn strength(effort: Effort) -> Strength {
    const MB: u64 = 1 << 20;
    let threads = |most: usize| cores().min(most) as u32;
    match effort {
        Effort::Fast => Strength { level: 1, dictionary: MB as u32, threads: threads(8), chunk: 4 * MB, block: 64 * MB },
        Effort::Balanced => Strength { level: 5, dictionary: 4 * MB as u32, threads: threads(3), chunk: 12 * MB, block: 128 * MB },
        Effort::Smallest => Strength { level: 9, dictionary: 16 * MB as u32, threads: 1, chunk: 256 * MB, block: 256 * MB },
    }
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
    let methods = |pack: bool| {
        let mut methods = Vec::new();
        if locked {
            methods.push(AesEncoderOptions::new(recipe.secret.seven()).into());
        }
        if pack {
            let mut options = if strength.threads > 1 {
                Lzma2Options::from_level_mt(strength.level, strength.threads, strength.chunk)
            } else {
                Lzma2Options::from_level(strength.level)
            };
            options.set_dictionary_size(strength.dictionary);
            options.set_cancellation(switches.cancel.clone());
            methods.push(options.into());
        } else {
            methods.push(EncoderConfiguration::new(EncoderMethod::COPY));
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
    let (mut plain, mut packed) = (Vec::new(), Vec::new());
    for source in plan.sources {
        ensure!(!switches.halted(), "Canceled");
        let ready = packed_already(&source.name)
            || (source.size >= PROBE_FROM && file_jobs::source_file(&source.path()).is_ok_and(|file| matches!(shrinks(&file, source.size), Ok(false))));
        if ready { packed.push(source) } else { plain.push(source) }
    }
    for (sources, pack) in [(plain, true), (packed, false)] {
        writer.set_content_methods(methods(pack));
        let mut group = Vec::new();
        let mut size = 0;
        for source in sources {
            if !group.is_empty() && (size + source.size > strength.block || group.len() >= MOST_IN_BLOCK) {
                push(&mut writer, std::mem::take(&mut group), switches, problems, &mut expected)?;
                size = 0;
            }
            size += source.size;
            group.push(source);
        }
        push(&mut writer, group, switches, problems, &mut expected)?;
    }
    writer.finish()?;
    let end = output.stream_position()?;
    let end = end.max(output.seek(SeekFrom::End(0))?);
    output.get_mut().cut(end);
    Ok(expected)
}

/// Writes one block. A file that cannot be read is taken out and the others are packed again.
fn push(writer: &mut ArchiveWriter<&mut BufWriter<Volumes>>, mut group: Vec<Source>, switches: &Switches, problems: &mut Vec<Problem>, expected: &mut Expected) -> Result<()> {
    let mut drop_out = |source: &Source, reason: String| {
        let path = source.path();
        problems.push(Problem { folder: path.parent().unwrap_or(&path).into(), source: path, reason, retry: false });
        switches.progress.copied.fetch_add(source.size, Ordering::Relaxed);
    };
    while !group.is_empty() {
        let ahead = Ahead::new(group.iter().map(|source| (source.path(), source.size)).collect());
        let reading = Rc::new(Reading { ahead: Some(ahead), ..Reading::default() });
        let readers = group.iter().enumerate().map(|(number, source)| SourceReader::new(Feed::new(source, number, None, switches, &reading))).collect();
        let Err(error) = writer.push_archive_entries(group.iter().map(entry).collect(), readers) else {
            expected.entries += group.len();
            expected.files += group.len() as u64;
            expected.bytes += reading.count.get();
            return Ok(());
        };
        ensure!(!switches.stopped(), "Canceled");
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
    Ok(())
}
