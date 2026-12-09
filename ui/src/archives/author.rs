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
    crate::file_jobs::publish(&output, &target)?;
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
