//! Pictures that Windows already has: the icons of apps and shortcuts, and stored thumbnails.

use std::{
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};

use image::RgbaImage;
use windows::{
    core::{Interface, HRESULT, PCWSTR},
    Win32::{
        Foundation::SIZE,
        Graphics::Gdi::{
            DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP,
        },
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
        },
        UI::Shell::{
            IShellItemImageFactory, IShellLinkW, SHCreateItemFromParsingName, ShellLink, SIIGBF, SIIGBF_ICONONLY, SIIGBF_INCACHEONLY,
            SIIGBF_THUMBNAILONLY, SLGP_RAWPATH,
        },
    },
};

use super::{attributes_block_preview, can_read_local, extension, is_video, OFFLINE};

/// Smaller pictures are read just as fast from the file itself.
const WORTH_ASKING: u64 = 1024 * 1024;

/// Files that carry an icon of their own.
pub(crate) fn has_icon(path: &Path) -> bool {
    matches!(extension(path).as_str(), "exe" | "lnk" | "msi" | "scr" | "appref-ms")
}

pub(crate) fn icon(path: &Path, edge: u32) -> Option<RgbaImage> {
    let com = Com::start();
    let safe = on_this_pc(path) && (extension(path) != "lnk" || target_is_here(path));
    let picture = safe.then(|| ask(path, edge, SIIGBF_ICONONLY)).flatten().map(trim);
    drop(com);
    picture
}

/// The thumbnail Windows stored earlier. This never opens the file, so files that are only online stay online.
pub(super) fn stored(path: &Path, edge: u32) -> Option<RgbaImage> {
    let data = std::fs::symlink_metadata(path).ok()?;
    let online = data.file_attributes() & OFFLINE != 0;
    if !(online || data.len() > WORTH_ASKING || is_video(&extension(path))) || !can_read_local(path) {
        return None;
    }
    let com = Com::start();
    let picture = ask(path, edge, SIIGBF(SIIGBF_THUMBNAILONLY.0 | SIIGBF_INCACHEONLY.0));
    drop(com);
    // A small one still beats none, but only when the file cannot be read here.
    picture.filter(|picture| online || picture.width().max(picture.height()) >= edge)
}

fn on_this_pc(path: &Path) -> bool {
    can_read_local(path)
        && path
            .ancestors()
            .all(|part| std::fs::symlink_metadata(part).is_ok_and(|data| !attributes_block_preview(data.file_attributes())))
}

/// A shortcut may point its icon at another computer. Looking there would tell that computer about this one.
fn target_is_here(path: &Path) -> bool {
    let check = || -> windows::core::Result<bool> {
        let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? };
        let wide = wide(path);
        unsafe { link.cast::<IPersistFile>()?.Load(PCWSTR(wide.as_ptr()), STGM_READ)? };
        let (mut target, mut place) = ([0; 1024], [0; 1024]);
        // Store apps have no path at all, which is fine.
        let _ = unsafe { link.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32) };
        let _ = unsafe { link.GetIconLocation(&mut place, &mut 0) };
        let local = [target, place].iter().all(|text| {
            let end = text.iter().position(|unit| *unit == 0).unwrap_or(text.len());
            here(&String::from_utf16_lossy(&text[..end]))
        });
        Ok(local)
    };
    check().unwrap_or(false)
}

fn here(text: &str) -> bool {
    let text = text.trim_start_matches('@');
    let path = Path::new(text);
    if text.starts_with(['\\', '/']) || text.contains("://") {
        return false;
    }
    if text.as_bytes().get(1) != Some(&b':') {
        return true;
    }
    can_read_local(path) && std::fs::symlink_metadata(path).map_or(true, |data| data.file_attributes() & OFFLINE == 0)
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

struct Com(HRESULT);

impl Com {
    fn start() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) })
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0.is_ok() {
            unsafe { CoUninitialize() };
        }
    }
}

fn ask(path: &Path, edge: u32, flags: SIIGBF) -> Option<RgbaImage> {
    let wide = wide(path);
    let edge = edge.clamp(16, 1024) as i32;
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let bitmap = item.GetImage(SIZE { cx: edge, cy: edge }, flags).ok()?;
        let picture = pixels(bitmap);
        let _ = DeleteObject(bitmap);
        picture
    }
}

unsafe fn pixels(bitmap: HBITMAP) -> Option<RgbaImage> {
    let mut info = BITMAP::default();
    if GetObjectW(bitmap, size_of::<BITMAP>() as i32, Some((&raw mut info).cast())) == 0 {
        return None;
    }
    let (width, height) = (info.bmWidth, info.bmHeight.abs());
    if !(1..=2048).contains(&width) || !(1..=2048).contains(&height) {
        return None;
    }
    let mut data = vec![0u8; width as usize * height as usize * 4];
    let mut header = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let screen = GetDC(None);
    let lines = GetDIBits(screen, bitmap, 0, height as u32, Some(data.as_mut_ptr().cast()), &mut header, DIB_RGB_COLORS);
    ReleaseDC(None, screen);
    if lines != height {
        return None;
    }
    let solid = data.chunks_exact(4).all(|pixel| pixel[3] == 0);
    for pixel in data.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        match pixel[3] {
            _ if solid => pixel[3] = 255,
            0 | 255 => {}
            // Windows stores colors already multiplied by their opacity.
            alpha => pixel[..3].iter_mut().for_each(|color| *color = (u32::from(*color) * 255 / u32::from(alpha)).min(255) as u8),
        }
    }
    RgbaImage::from_raw(width as u32, height as u32, data)
}

/// Old apps only have a small icon, which Windows puts in the corner of a large empty picture.
fn trim(picture: RgbaImage) -> RgbaImage {
    let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, pixel) in picture.enumerate_pixels() {
        if pixel[3] > 0 {
            (left, top, right, bottom) = (left.min(x), top.min(y), right.max(x + 1), bottom.max(y + 1));
        }
    }
    if left >= right || (right - left).max(bottom - top) * 5 > picture.width().max(picture.height()) * 3 {
        return picture;
    }
    image::imageops::crop_imm(&picture, left, top, right - left, bottom - top).to_image()
}

/// Makes a shortcut the way Windows does, for the tests and the tour.
#[cfg(any(test, feature = "desktop-acceptance"))]
pub(crate) fn make_shortcut(at: &Path, target: &Path, icon: Option<&str>) {
    let com = Com::start();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
        link.SetPath(PCWSTR(wide(target).as_ptr())).unwrap();
        if let Some(icon) = icon {
            link.SetIconLocation(PCWSTR(wide(Path::new(icon)).as_ptr()), 0).unwrap();
        }
        link.cast::<IPersistFile>().unwrap().Save(PCWSTR(wide(at).as_ptr()), true).unwrap();
    }
    drop(com);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_show_their_icon_and_other_computers_are_left_alone() {
        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let picture = icon(&system.join("notepad.exe"), 64).expect("the icon of Notepad");
        assert!(picture.width() <= 64 && picture.pixels().any(|pixel| pixel[3] == 255));
        assert!(has_icon(Path::new("C:/a/Prism.LNK")) && !has_icon(Path::new("C:/a/photo.png")));
        assert!(!here(r"\\server\share\app.exe") && !here("https://example.com/a.ico") && !here("//server/a.ico"));
        assert!(here("") && here(r"%SystemRoot%\System32\shell32.dll") && here(&system.join("notepad.exe").to_string_lossy()));
    }

    #[test]
    fn a_shortcut_cannot_send_velocity_to_another_computer() {
        let folder = tempfile::tempdir().unwrap();
        let notepad = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/notepad.exe");
        let (good, bad) = (folder.path().join("good.lnk"), folder.path().join("bad.lnk"));
        make_shortcut(&good, &notepad, None);
        make_shortcut(&bad, &notepad, Some(r"\\velocity-test.invalid\share\a.ico"));
        assert!(icon(&good, 48).is_some());
        assert!(icon(&bad, 48).is_none());
    }

    #[test]
    fn a_small_icon_in_a_large_picture_is_cut_out() {
        let mut picture = RgbaImage::new(256, 256);
        for (x, y) in [(10, 10), (41, 41)] {
            picture.put_pixel(x, y, image::Rgba([1, 2, 3, 255]));
        }
        assert_eq!(trim(picture.clone()).dimensions(), (32, 32));
        picture.put_pixel(200, 200, image::Rgba([1, 2, 3, 255]));
        assert_eq!(trim(picture).dimensions(), (256, 256));
    }
}
