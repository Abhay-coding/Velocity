//! Old archives store names in the encoding of the PC that made them and do not say which.
use windows_sys::Win32::Globalization::{GetOEMCP, MultiByteToWideChar, WideCharToMultiByte, MB_ERR_INVALID_CHARS};

/// How the names of one archive are written. All of them share one encoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Encoding {
    Utf8,
    Page(u32),
}

const JAPANESE: u32 = 932;
const CHINESE: u32 = 936;
const KOREAN: u32 = 949;
const TRADITIONAL: u32 = 950;
const RUSSIAN: u32 = 866;
const EAST_ASIAN: [u32; 4] = [JAPANESE, CHINESE, KOREAN, TRADITIONAL];

/// Very common in file names. They decide between encodings that allow the same bytes.
const COMMON: [(u32, &str); 4] = [
    (JAPANESE, "日本語の新規年月写真資料"),
    (CHINESE, "的一是不了在人有我他这中大来上国文件新建图片资料年月日第下载"),
    (KOREAN, "이가다는을의에한사진문서년월일자료파일새폴더"),
    (TRADITIONAL, "的一是不了在人有我他這中大來上國文件新增圖片資料年月日第下載"),
];

impl Encoding {
    /// Finds the encoding that fits the names best.
    pub fn of<'a>(names: impl Iterator<Item = &'a [u8]>) -> Self {
        let names: Vec<_> = names.filter(|name| !name.is_ascii()).take(2000).collect();
        if names.iter().all(|name| std::str::from_utf8(name).is_ok()) {
            return Self::Utf8;
        }
        let own = unsafe { GetOEMCP() };
        let western = if EAST_ASIAN.contains(&own) || own == RUSSIAN || own == 65001 { 437 } else { own };
        let mut best = (0.35, western);
        for page in EAST_ASIAN.into_iter().chain([RUSSIAN, western]) {
            let Some(score) = score(&names, page) else { continue };
            let score = if page == own { score * 1.15 } else { score };
            if score > best.0 {
                best = (score, page);
            }
        }
        Self::Page(best.1)
    }

    pub fn read(self, name: &[u8]) -> String {
        if let Ok(name) = std::str::from_utf8(name) {
            // Some programs mix both. Chance does not produce valid UTF-8.
            if self == Self::Utf8 || name.is_ascii() || name.chars().filter(|ch| !ch.is_ascii()).count() > 2 {
                return name.into();
            }
        }
        let page = match self {
            Self::Utf8 => unsafe { GetOEMCP() },
            Self::Page(page) => page,
        };
        decode(name, page, 0).unwrap_or_else(|| String::from_utf8_lossy(name).into_owned())
    }
}

fn decode(name: &[u8], page: u32, flags: u32) -> Option<String> {
    if name.is_empty() {
        return Some(String::new());
    }
    let mut wide = vec![0; name.len()];
    let length = i32::try_from(name.len()).ok()?;
    let count = unsafe { MultiByteToWideChar(page, flags, name.as_ptr(), length, wide.as_mut_ptr(), length) };
    (count > 0).then(|| String::from_utf16_lossy(&wide[..count as usize]))
}

pub(super) fn encode(text: &str, page: u32) -> Vec<u8> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut bytes = vec![0; wide.len() * 4];
    let count = unsafe {
        WideCharToMultiByte(page, 0, wide.as_ptr(), wide.len() as i32, bytes.as_mut_ptr(), bytes.len() as i32, std::ptr::null(), std::ptr::null_mut())
    };
    bytes.truncate(count.max(0) as usize);
    bytes
}

/// From 0 for nonsense to about 1 for ordinary text. None when a name cannot be read at all.
fn score(names: &[&[u8]], page: u32) -> Option<f64> {
    let double = EAST_ASIAN.contains(&page);
    let common = COMMON.iter().find(|(of, _)| *of == page).map_or("", |(_, text)| text);
    let (mut sum, mut count) = (0., 0.);
    for name in names {
        let text = decode(name, page, MB_ERR_INVALID_CHARS)?;
        if double && text.chars().any(|ch| common.contains(ch)) {
            sum += 0.3;
        }
        let mut at = 0;
        while let Some(&byte) = name.get(at) {
            if byte.is_ascii() {
                at += 1;
                continue;
            }
            let beside = |at: Option<usize>| at.and_then(|at| name.get(at)).is_some_and(u8::is_ascii_alphabetic);
            let (weight, size) = if double { east_asian(page, byte, name.get(at + 1).copied()) } else { (single(page, byte), 1) };
            // Latin letters with one odd sign between them are Western words.
            let inside = beside(at.checked_sub(1)) || beside(Some(at + size));
            sum += if inside && (double || page == RUSSIAN) { weight * 0.4 } else { weight };
            count += 1.;
            at += size;
        }
    }
    (count > 0.).then(|| sum / count)
}

fn east_asian(page: u32, lead: u8, trail: Option<u8>) -> (f64, usize) {
    if page == JAPANESE && matches!(lead, 0xA0..=0xDF) {
        return (0.15, 1);
    }
    let Some(trail) = trail else { return (0., 1) };
    let high = matches!(trail, 0xA1..=0xFE);
    let weight = match (page, lead) {
        (JAPANESE, 0x82 | 0x83 | 0x88..=0x97) => 1.,
        (JAPANESE, 0x81) => 0.6,
        (JAPANESE, 0x98..=0x9F | 0xE0..=0xEA) => 0.3,
        (CHINESE, 0xB0..=0xD7) if high => 1.,
        (CHINESE, 0xA1..=0xA3) if high => 0.6,
        (CHINESE, 0xD8..=0xF7) if high => 0.3,
        (KOREAN, 0xB0..=0xC8) if high => 0.97,
        (KOREAN, 0xA1..=0xA3) if high => 0.5,
        (KOREAN, 0xCA..=0xFD) if high => 0.2,
        (TRADITIONAL, 0xA4..=0xC6) => 0.98,
        (TRADITIONAL, 0xA1..=0xA3) => 0.5,
        (TRADITIONAL, 0xC9..=0xF9) => 0.3,
        _ => 0.05,
    };
    (weight, 2)
}

fn single(page: u32, byte: u8) -> f64 {
    match (page, byte) {
        (RUSSIAN, 0x80..=0xAF | 0xE0..=0xF1) => 0.95,
        (RUSSIAN, _) => 0.05,
        (_, 0x80..=0xA5) => 0.7,
        (850, 0xB5..=0xB7 | 0xC6 | 0xC7 | 0xD0..=0xD8 | 0xE0..=0xED) => 0.6,
        _ => 0.1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_older_pcs_are_read_as_they_were_written() {
        for (page, names) in [
            (932, vec!["日本語.txt", "写真/夏休み.jpg", "見積書_2009年.xls", "カタログ.pdf"]),
            (936, vec!["中文.txt", "照片/北京旅游.jpg", "合同书（最终版）.doc", "新建文件夹/说明.txt"]),
            (949, vec!["한국어.txt", "사진/여름휴가.jpg", "계약서 최종.doc"]),
            (950, vec!["繁體中文.txt", "照片/臺北旅遊.jpg", "合約書.doc"]),
            (866, vec!["Документы/отчёт.txt", "Фото 2008.jpg"]),
            (437, vec!["café.txt", "Müller Straße.doc", "año.txt"]),
        ] {
            let raw: Vec<_> = names.iter().map(|name| encode(name, page)).collect();
            let encoding = Encoding::of(raw.iter().map(Vec::as_slice));
            let read: Vec<_> = raw.iter().map(|name| encoding.read(name)).collect();
            assert_eq!(read, names, "page {page}, read as {encoding:?}");
            // One short name is all that many archives have.
            for (raw, name) in raw.iter().zip(&names) {
                assert_eq!(Encoding::of(std::iter::once(raw.as_slice())).read(raw), *name, "page {page} alone");
            }
        }
        let modern = "Überblick 日本.txt".as_bytes();
        assert_eq!(Encoding::of(std::iter::once(modern)).read(modern), "Überblick 日本.txt");
    }
}
