//! A Recycle Bin of its own for tests and desktop acceptance, so they never change the user's.
//! It keeps the records that Windows keeps. Set VELOCITY_REAL_WINDOWS to use the real one.
use std::{
    fs, io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
    time::SystemTime,
};

pub(super) fn folder() -> Option<PathBuf> {
    std::env::var_os("VELOCITY_REAL_WINDOWS").is_none()
        .then(|| std::env::temp_dir().join(format!("velocity-pretend-bin-{}", std::process::id())))
}

/// Returns false when the real Recycle Bin was asked for.
pub(crate) fn take(paths: &[&Path]) -> io::Result<bool> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let Some(bin) = folder() else { return Ok(false) };
    fs::create_dir_all(&bin)?;
    for path in paths {
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let original = crate::file_jobs::long_name(parent).join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
        let size = path.symlink_metadata()?.len();
        let since_1970 = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_err(io::Error::other)?;
        let deleted = (since_1970.as_secs() + super::recycle_bin::EPOCH) * 10_000_000;
        let name: Vec<u16> = original.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut record = 2u64.to_le_bytes().to_vec();
        record.extend(size.to_le_bytes());
        record.extend(deleted.to_le_bytes());
        record.extend((name.len() as u32).to_le_bytes());
        record.extend(name.iter().flat_map(|unit| unit.to_le_bytes()));
        let code = format!("{:06}", NEXT.fetch_add(1, Ordering::Relaxed));
        // The bin is in the temporary folder. Items on another drive cannot be moved there.
        fs::rename(path, bin.join(format!("$R{code}")))?;
        fs::write(bin.join(format!("$I{code}")), record)?;
    }
    Ok(true)
}
