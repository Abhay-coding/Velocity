use std::{
    collections::HashSet,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use windows::{
    core::{RuntimeType, HSTRING},
    Foundation::{AsyncStatus, IAsyncOperation},
    Globalization::Language,
    Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, BitmapRotation, BitmapTransform,
        ColorManagementMode, ExifOrientationMode,
    },
    Media::Ocr::OcrEngine,
    Storage::{FileAccessMode, StorageFile},
    Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
};

use super::content::{walk, Doc, Index};
use crate::file_jobs::{self, Identity};

pub(super) fn language_key(value: &str) -> Result<String> {
    let tags = value
        .split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .collect::<Vec<_>>();
    ensure!(
        tags.len() <= 2
            && tags.iter().all(|tag| tag.len() <= 32
                && tag
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')),
        "Use up to two Windows language tags, such as en-US, hi-IN"
    );
    Ok(tags.join(","))
}

fn eligible(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["png", "jpg", "jpeg", "bmp", "webp"]
                .iter()
                .any(|kind| ext.eq_ignore_ascii_case(kind))
        })
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

fn complete<T: RuntimeType + 'static>(
    operation: IAsyncOperation<T>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<T> {
    while operation.Status()? == AsyncStatus::Started {
        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
            let _ = operation.Cancel();
            anyhow::bail!("OCR canceled or timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(operation.GetResults()?)
}

pub(super) fn scan(root: &Path, tags: &str, cancel: &AtomicBool) -> Result<Index> {
    let started = Instant::now();
    let deadline = started + Duration::from_secs(25);
    // WinRT caches agile activation factories across worker threads. Keep the MTA
    // alive for their process lifetime, including after a failed language lookup.
    static MTA: std::sync::LazyLock<windows::core::Result<()>> =
        std::sync::LazyLock::new(|| unsafe {
            windows::Win32::System::Com::CoIncrementMTAUsage().map(|_| ())
        });
    (*MTA).clone()?;
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED)?;
    }
    let _apartment = Apartment;
    let engines = if tags.is_empty() {
        vec![OcrEngine::TryCreateFromUserProfileLanguages()
            .context("Install a Windows OCR language to search images")?]
    } else {
        tags.split(',')
            .map(|tag| {
                let language = Language::CreateLanguage(&HSTRING::from(tag))?;
                ensure!(OcrEngine::IsLanguageSupported(&language)?,
                    "Windows OCR language {tag} is unavailable");
                OcrEngine::TryCreateFromLanguage(&language)
                    .with_context(|| format!("Windows OCR language {tag} is unavailable"))
            })
            .collect::<Result<Vec<_>>>()?
    };
    let files = walk(root, 12_000, cancel)?;
    let mut index = Index {
        docs: Vec::new(),
        bytes: 0,
        elapsed: Duration::ZERO,
        partial: files.partial,
        skipped: files.skipped,
    };
    for (position, path) in files
        .files
        .into_iter()
        .filter(|path| eligible(path))
        .enumerate()
    {
        ensure!(!cancel.load(Ordering::Acquire), "Canceled");
        if position >= 48 || Instant::now() >= deadline {
            index.partial = true;
            break;
        }
        match recognize(&path, &engines, cancel, deadline) {
            Ok((identity, lines)) if !lines.is_empty() => {
                index.bytes += lines
                    .iter()
                    .map(|line| line.capacity() + std::mem::size_of::<String>())
                    .sum::<usize>();
                index.docs.push(Doc {
                    path,
                    identity,
                    lines,
                });
            }
            Ok(_) => {}
            Err(_) => index.skipped += 1,
        }
    }
    ensure!(!cancel.load(Ordering::Acquire), "Canceled");
    index.elapsed = started.elapsed();
    Ok(index)
}

fn recognize(
    path: &Path,
    engines: &[OcrEngine],
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<(Identity, Vec<String>)> {
    let _parents = file_jobs::pin_folders(path.parent().context("No parent folder")?)?;
    let pinned = file_jobs::source_file(path)?;
    ensure!(
        pinned.metadata()?.len() <= 24 * 1024 * 1024,
        "Image exceeds OCR size limit"
    );
    let id = Identity::read(&pinned)?;
    let source = complete(
        StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))?,
        cancel,
        deadline,
    )?;
    let stream = complete(source.OpenAsync(FileAccessMode::Read)?, cancel, deadline)?;
    let decoder = complete(BitmapDecoder::CreateAsync(&stream)?, cancel, deadline)?;
    let (width, height) = (decoder.PixelWidth()?, decoder.PixelHeight()?);
    ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) <= 48_000_000,
        "Image exceeds OCR pixel limit"
    );
    let ceiling = OcrEngine::MaxImageDimension()?.min(2_000);
    let scale = (f64::from(ceiling) / f64::from(width.max(height))).min(1.);
    let mut primary = Vec::new();
    let mut best_score = 0;
    for angle in [
        BitmapRotation::None,
        BitmapRotation::Clockwise90Degrees,
        BitmapRotation::Clockwise180Degrees,
        BitmapRotation::Clockwise270Degrees,
    ] {
        let transform = BitmapTransform::new()?;
        transform.SetScaledWidth((f64::from(width) * scale).max(1.) as u32)?;
        transform.SetScaledHeight((f64::from(height) * scale).max(1.) as u32)?;
        transform.SetRotation(angle)?;
        let bitmap = complete(
            decoder.GetSoftwareBitmapTransformedAsync(
                BitmapPixelFormat::Bgra8,
                BitmapAlphaMode::Ignore,
                &transform,
                ExifOrientationMode::IgnoreExifOrientation,
                ColorManagementMode::DoNotColorManage,
            )?,
            cancel,
            deadline,
        )?;
        let mut lines = Vec::new();
        let mut seen = HashSet::new();
        for engine in engines {
            let result = complete(engine.RecognizeAsync(&bitmap)?, cancel, deadline)?;
            let vector = result.Lines()?;
            for i in 0..vector.Size()?.min(250) {
                let text = vector
                    .GetAt(i)?
                    .Text()?
                    .to_string()
                    .chars()
                    .take(1_024)
                    .collect::<String>();
                if !text.is_empty() && seen.insert(text.clone()) {
                    lines.push(text);
                }
            }
        }
        let score = lines
            .iter()
            .map(|line| {
                line.split_whitespace()
                    .filter(|token| token.chars().filter(|ch| ch.is_alphabetic()).count() >= 2)
                    .count()
            })
            .sum::<usize>();
        if score > best_score {
            best_score = score;
            primary = lines;
        }
    }
    Ok((id, primary))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_language_pairs_without_silently_switching_languages() {
        assert_eq!(language_key("en-US, hi-IN").unwrap(), "en-US,hi-IN");
        assert!(language_key("en-US,hi-IN,es-ES").is_err());
        assert!(language_key("English UK").is_err());
    }

    #[test]
    #[ignore = "requires the Windows OCR language and Phase 9 image fixtures"]
    fn recognizes_upright_and_rotated_windows_fixtures() {
        let root = std::env::var_os("VELOCITY_OCR_FIXTURES").unwrap();
        let cancel = AtomicBool::new(false);
        // Retry on a new worker after an unavailable language, as the desktop does.
        std::thread::scope(|threads| {
            threads.spawn(|| assert!(scan(Path::new(&root), "en-US,zz-ZZ", &cancel).is_err()));
        });
        let index = scan(Path::new(&root), "en-US", &cancel).unwrap();
        let hits = index.exact("reference number", &cancel);
        assert_eq!(hits.len(), 2, "{:?}", index.docs);
        println!("{}", index.status());
    }

    #[test]
    #[ignore = "requires English and Hindi Windows OCR packs and a mixed-language fixture"]
    fn recognizes_two_languages_in_one_image() {
        let root = std::env::var_os("VELOCITY_OCR_MIXED").unwrap();
        let cancel = AtomicBool::new(false);
        let index = scan(Path::new(&root), "en-US,hi-IN", &cancel).unwrap();
        assert!(!index.exact("reference number", &cancel).is_empty());
        assert!(!index.exact("परीक्षण", &cancel).is_empty());
    }
}
