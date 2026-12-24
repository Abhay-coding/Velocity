use std::{
    io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

use super::{system_reader, zip_reader};

const MAX_INPUT: u64 = 128 * 1024 * 1024;

pub(crate) fn create(
    paths: &[PathBuf],
    folder: &Path,
    format: i32,
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    let deadline = Instant::now() + Duration::from_secs(45);
    let (basename, stage_name) = match format {
        0 => ("Selection.zip", "staged.zip"),
        1 => ("Selection.7z", "staged.7z"),
        2 => ("Selection.tar.zst", "staged.tar.zst"),
        _ => anyhow::bail!("Unknown archive format"),
    };
    ensure!(
        !paths.is_empty() && paths.len() <= 250,
        "Select between 1 and 250 files"
    );
    let _target = crate::file_jobs::pin_folders(folder)?;
    let stage = tempfile::Builder::new()
        .prefix(".velocity-archive-")
        .tempdir_in(folder)?;
    let output = stage.path().join(stage_name);
    let mut entries = Vec::with_capacity(paths.len());
    let mut names = std::collections::HashSet::new();
    let mut total = 0u64;
    for path in paths {
        zip_reader::check_job(cancel, deadline)?;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("File name is not valid Unicode")?;
        ensure!(
            zip_reader::safe_name(name) && names.insert(name.to_lowercase()),
            "Archive member names must be distinct and valid ({name})"
        );
        let parents =
            crate::file_jobs::pin_folders(path.parent().context("File has no containing folder")?)?;
        let file = crate::file_jobs::source_file(path)?;
        let size = file.metadata()?.len();
        total = total.saturating_add(size);
        ensure!(total <= MAX_INPUT, "Archive input exceeds 128 MiB");
        entries.push((name, file, size, parents));
    }
    if format == 0 {
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .read(true)
            .open(&output)?;
        let mut writer = ZipWriter::new(file);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, input, size, _) in &mut entries {
            writer.start_file(*name, options)?;
            zip_reader::copy_bounded(input, &mut writer, *size, MAX_INPUT, cancel, deadline)?;
        }
        writer.finish()?.sync_all()?;
        let mut verify = zip::ZipArchive::new(std::fs::File::open(&output)?)?;
        for (index, (name, _, size, _)) in entries.iter().enumerate() {
            let input = verify.by_index(index)?;
            ensure!(
                input.name()? == *name && input.size() == *size,
                "ZIP verification failed"
            );
            zip_reader::copy_bounded(input, io::sink(), *size, MAX_INPUT, cancel, deadline)?;
        }
    } else {
        let parent = paths[0].parent().unwrap();
        ensure!(
            paths.iter().all(|path| path.parent() == Some(parent)),
            "Select files from one directory for this format"
        );
        let tar = PathBuf::from(
            std::env::var_os("SystemRoot").context("Windows system directory unavailable")?,
        )
        .join("System32/tar.exe");
        let mut command = Command::new(tar);
        if format == 1 {
            command.arg("--format=7zip");
        } else {
            command.args(["--format=pax", "--zstd"]);
        }
        let mut child = command
            .arg("-cf")
            .arg(&output)
            .arg("-C")
            .arg(parent)
            .arg("--")
            .args(
                entries
                    .iter()
                    .map(|(name, _, _, _)| Path::new(".").join(name)),
            )
            .creation_flags(0x08000000)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        loop {
            if let Err(error) = zip_reader::check_job(cancel, deadline) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
            if let Some(status) = child.try_wait()? {
                ensure!(status.success(), "Windows could not create this archive");
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let archive = system_reader::list(output.clone(), cancel)?;
        ensure!(
            archive.members.len() == entries.len(),
            "Archive verification found missing members"
        );
        for (name, _, size, _) in &entries {
            zip_reader::check_job(cancel, deadline)?;
            let member = archive
                .members
                .iter()
                .find(|member| member.name == *name && member.size == *size)
                .context("Archive verification found a mismatched member")?;
            system_reader::copy_member(
                &archive,
                member,
                "",
                cancel,
                deadline,
                MAX_INPUT,
                io::sink(),
            )?;
        }
    }
    zip_reader::check_job(cancel, deadline)?;
    let target = crate::file_jobs::available_output(folder, basename.as_ref())?;
    crate::file_jobs::publish_fresh(&output, &target)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishes_verified_archives_and_preserves_an_existing_name() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("notes.txt");
        std::fs::write(&source, b"Archive authoring fixture").unwrap();
        let paths = [source];
        let cancel = AtomicBool::new(false);
        for (format, expected) in ["Selection.zip", "Selection.7z", "Selection.tar.zst"]
            .into_iter()
            .enumerate()
        {
            let output = create(&paths, folder.path(), format as i32, &cancel).unwrap();
            assert_eq!(output.file_name().unwrap(), expected);
        }
        let output = create(&paths, folder.path(), 0, &cancel).unwrap();
        assert_eq!(output.file_name().unwrap(), "Selection (2).zip");
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(create(&paths, folder.path(), 0, &cancel).is_err());
        assert!(!folder.path().join("Selection (3).zip").exists());
    }
}

pub(crate) fn append_zip(
    target: &Path,
    sources: &[PathBuf],
    password: &str,
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    use std::io::{Seek, SeekFrom};
    let deadline = Instant::now() + Duration::from_secs(45);
    zip_reader::check_job(cancel, deadline)?;
    ensure!(zip_reader::is_zip(target), "Choose an existing ZIP archive");
    ensure!(
        !sources.is_empty() && sources.len() <= 250,
        "Select between 1 and 250 files"
    );
    let parent = target
        .parent()
        .context("Archive has no containing directory")?;
    let _parents = crate::file_jobs::pin_folders(parent)?;
    let (mut original, identity) = crate::file_jobs::open_for_replacement(target)?;
    let archive_len = original.metadata()?.len();
    ensure!(archive_len <= MAX_INPUT, "ZIP input exceeds 128 MiB");
    let archive = zip::ZipArchive::new(&mut original)?;
    ensure!(
        !archive.has_duplicate_names() && archive.len() <= zip_reader::MAX_ENTRIES,
        "The ZIP directory is ambiguous or exceeds its limits"
    );
    let mut names = std::collections::HashSet::new();
    let mut members = Vec::new();
    let mut total = 0u64;
    let mut encrypted = false;
    for index in 0..archive.len() {
        zip_reader::check_job(cancel, deadline)?;
        let item = archive.by_index_data(index)?;
        ensure!(!item.is_symlink(), "ZIPs containing links cannot be edited");
        let name = item.name()?.into_owned();
        ensure!(
            zip_reader::safe_name(name.trim_end_matches('/')),
            "ZIP contains an unsafe member name"
        );
        ensure!(
            names.insert(name.to_lowercase()),
            "ZIP contains ambiguous member paths"
        );
        encrypted |= item.encrypted();
        total = total.saturating_add(item.size());
        members.push((name, item.size(), item.crc32(), item.encrypted()));
    }
    ensure!(
        !encrypted || !password.is_empty(),
        "Enter the ZIP password to preserve protection and verify the edit"
    );
    drop(archive);
    original.seek(SeekFrom::Start(0))?;
    let stage = tempfile::Builder::new()
        .prefix(".velocity-zip-")
        .tempdir_in(parent)?;
    let staged_path = stage.path().join("updated.zip");
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&staged_path)?;
    zip_reader::copy_bounded(
        &mut original,
        &mut file,
        archive_len,
        MAX_INPUT,
        cancel,
        deadline,
    )?;
    let mut writer = ZipWriter::new_append(file)?;
    let default = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for source in sources {
        zip_reader::check_job(cancel, deadline)?;
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .context("Source has no Unicode filename")?;
        ensure!(
            crate::archives::valid_filename(name) && names.insert(name.to_lowercase()),
            "ZIP already contains an entry named {name}"
        );
        let _directories =
            crate::file_jobs::pin_folders(source.parent().context("Source folder unavailable")?)?;
        let input = crate::file_jobs::source_file(source)?;
        ensure!(
            !crate::file_jobs::file_identity(source)?.same_object(identity),
            "Do not add a ZIP to itself"
        );
        let size = input.metadata()?.len();
        total = total.saturating_add(size);
        ensure!(
            total <= MAX_INPUT,
            "ZIP editing exceeds the 128 MiB expanded data limit"
        );
        let options = if encrypted {
            default.with_aes_encryption(zip::AesMode::Aes256, password)
        } else {
            default
        };
        writer.start_file(name, options)?;
        zip_reader::copy_bounded(input, &mut writer, size, MAX_INPUT, cancel, deadline)?;
    }
    let mut result = writer.finish()?;
    result.sync_all()?;
    result.seek(SeekFrom::Start(0))?;
    let mut verify = zip::ZipArchive::new(result)?;
    ensure!(
        verify.len() == members.len() + sources.len(),
        "The staged ZIP is missing entries"
    );
    for index in 0..verify.len() {
        zip_reader::check_job(cancel, deadline)?;
        let info = verify.by_index_data(index)?;
        if let Some((name, size, crc, protected)) = members.get(index) {
            ensure!(
                info.name()? == *name
                    && info.size() == *size
                    && info.crc32() == *crc
                    && info.encrypted() == *protected,
                "Existing ZIP entry did not survive the rewrite"
            );
        } else {
            ensure!(
                info.encrypted() == encrypted,
                "New ZIP member has unexpected password protection"
            );
        }
        let size = info.size();
        let protection = info.encrypted();
        let member = if protection {
            verify.by_index_decrypt(index, password.as_bytes())?
        } else {
            verify.by_index(index)?
        };
        zip_reader::copy_bounded(member, io::sink(), size, MAX_INPUT, cancel, deadline)?;
    }
    drop(verify);
    zip_reader::check_job(cancel, deadline)?;
    let recovery = tempfile::Builder::new()
        .prefix("Velocity ZIP backup open-")
        .tempdir_in(parent)?;
    let backup = recovery
        .path()
        .join(target.file_name().context("ZIP has no filename")?);
    let replaced = crate::file_jobs::replace_with_backup(target, &staged_path, &backup, identity);
    if replaced.is_ok() || backup.symlink_metadata().is_ok() {
        let _ = recovery.keep();
    }
    replaced.map(|_| backup)
}

#[cfg(test)]
mod edit_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn canceled_or_unverified_protected_edit_keeps_original_and_verified_edit_preserves_password() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("protected.zip");
        let source = directory.path().join("new.txt");
        std::fs::write(&source, b"new content").unwrap();
        let mut zip = ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file(
            "original.txt",
            SimpleFileOptions::default()
                .with_aes_encryption(zip::AesMode::Aes256, "fixture password"),
        )
        .unwrap();
        zip.write_all(b"original protected content").unwrap();
        zip.finish().unwrap();
        let original = std::fs::read(&path).unwrap();
        let sources = [source];
        let cancel = AtomicBool::new(true);
        assert!(append_zip(&path, &sources, "fixture password", &cancel).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        cancel.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(append_zip(&path, &sources, "wrong password", &cancel).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let backup = append_zip(&path, &sources, "fixture password", &cancel).unwrap();
        assert_eq!(std::fs::read(backup).unwrap(), original);
        let archive = zip_reader::list(path, &cancel).unwrap();
        assert_eq!(archive.members.len(), 2);
        for member in &archive.members {
            assert!(member.encrypted);
            assert!(zip_reader::preview(&archive, member, "fixture password", &cancel).is_ok());
        }
    }
}
