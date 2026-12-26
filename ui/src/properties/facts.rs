//! What Windows knows about a file or folder. Everything here only reads.
use std::{
    fs::{self, File},
    io::{self, Read},
    mem::{size_of, zeroed},
    os::windows::{ffi::OsStrExt, fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
};

use windows::{
    core::{PCWSTR, PWSTR},
    Win32::{
        Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES,
        System::Com::{CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ},
        UI::Shell::{
            AssocQueryStringW, IShellItem2, IShellLinkW, SHCreateItemFromParsingName, SHGetFileInfoW, ShellLink, ASSOCF_NONE, ASSOCSTR_FRIENDLYAPPNAME, SHFILEINFOW,
            SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SLGP_RAWPATH,
            PropertiesSystem::{IPropertyDescription, IPropertyDescriptionList, IPropertyStore, GETPROPERTYSTOREFLAGS, GPS_BESTEFFORT, GPS_FASTPROPERTIESONLY, PDFF_DEFAULT, PROPERTYKEY},
        },
    },
};
use windows_core::Interface;
use windows_sys::Win32::{
    Foundation::{LocalFree, ERROR_SUCCESS},
    Security::{
        Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT},
        Cryptography::{
            BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData, CertGetNameStringW, BCRYPT_HASH_HANDLE, BCRYPT_MD5_ALG_HANDLE, CERT_NAME_SIMPLE_DISPLAY_TYPE,
        },
        GetAce, LookupAccountSidW,
        WinTrust::{
            WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA,
            WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
        },
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    },
    Storage::FileSystem::{
        FileFullDirectoryInfo, FileFullDirectoryRestartInfo, GetFileInformationByHandleEx, FILE_FLAG_BACKUP_SEMANTICS, FILE_FULL_DIR_INFO, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
};

/// Kept online by OneDrive and similar apps. Reading one would download it.
pub(super) const ONLINE: u32 = 0x0040_1000;
const DIRECTORY: u32 = 0x10;
const REPARSE: u32 = 0x400;
/// Tags of links to another place, like junctions. Placeholders of OneDrive do not have this bit.
const SURROGATE: u32 = 0x2000_0000;

pub(super) type Rows = Vec<(String, String)>;

pub(super) fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().map(|unit| if unit == u16::from(b'/') { u16::from(b'\\') } else { unit }).chain([0]).collect()
}

fn text(units: &[u16]) -> String {
    String::from_utf16_lossy(&units[..units.iter().position(|unit| *unit == 0).unwrap_or(units.len())])
}

/// Takes a text that Windows allocated.
unsafe fn take(words: PWSTR) -> String {
    let copy = words.to_string().unwrap_or_default();
    CoTaskMemFree(Some(words.0.cast()));
    copy
}

/// "PDF document", as File Explorer calls it.
pub(super) fn type_name(path: &Path, attributes: u32) -> String {
    let mut info = SHFILEINFOW::default();
    let name = wide(path);
    unsafe { SHGetFileInfoW(PCWSTR(name.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attributes), Some(&mut info), size_of::<SHFILEINFOW>() as u32, SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES) };
    text(&info.szTypeName)
}

/// The app that opens files like this one.
pub(super) fn opens_with(path: &Path) -> Option<String> {
    let kind = format!(".{}\0", path.extension()?.to_str()?).encode_utf16().collect::<Vec<_>>();
    let mut name = [0u16; 260];
    let mut length = name.len() as u32;
    unsafe { AssocQueryStringW(ASSOCF_NONE, ASSOCSTR_FRIENDLYAPPNAME, PCWSTR(kind.as_ptr()), PCWSTR::null(), PWSTR(name.as_mut_ptr()), &mut length) }.ok().ok()?;
    Some(text(&name)).filter(|name| !name.is_empty())
}

pub(super) fn shortcut_target(path: &Path) -> Option<String> {
    let mut target = [0u16; 1024];
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let name = wide(path);
        link.cast::<IPersistFile>().ok()?.Load(PCWSTR(name.as_ptr()), STGM_READ).ok()?;
        link.GetPath(&mut target, null_mut(), SLGP_RAWPATH.0 as u32).ok()?;
    }
    Some(text(&target)).filter(|target| !target.is_empty())
}

fn mark(path: &Path) -> PathBuf {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    stream.into()
}

/// Files from the internet carry a mark. The result is the site, empty when the mark does not name one.
pub(super) fn downloaded_from(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(mark(path)).ok()?.take(8192).read_to_end(&mut bytes).ok()?;
    let words = String::from_utf8_lossy(&bytes);
    let value = |name: &str| words.lines().find_map(|line| line.trim().strip_prefix(name));
    if !matches!(value("ZoneId="), Some("3" | "4")) {
        return None;
    }
    let site = [value("ReferrerUrl="), value("HostUrl=")].into_iter().flatten().filter_map(|link| url::Url::parse(link).ok()).find_map(|link| link.host_str().map(str::to_owned));
    Some(site.unwrap_or_default())
}

pub(super) fn unblock(path: &Path) -> io::Result<()> {
    fs::remove_file(mark(path))
}

/// Everything the file says about itself, in the groups that File Explorer uses.
pub(super) fn details(path: &Path, online: bool) -> windows::core::Result<Rows> {
    const FULL_DETAILS: PROPERTYKEY = PROPERTYKEY { fmtid: windows_core::GUID::from_u128(0xc9944a21_a406_48fe_8225_aec7e24c211b), pid: 2 };
    let name = wide(path);
    let mut rows = Rows::new();
    let mut heading = None;
    unsafe {
        let item: IShellItem2 = SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None)?;
        let list: IPropertyDescriptionList = item.GetPropertyDescriptionList(&FULL_DETAILS)?;
        let flags = GETPROPERTYSTOREFLAGS(GPS_BESTEFFORT.0 | if online { GPS_FASTPROPERTIESONLY.0 } else { 0 });
        let store: IPropertyStore = item.GetPropertyStore(flags).or_else(|_| item.GetPropertyStore(GPS_FASTPROPERTIESONLY))?;
        for index in 0..list.GetCount()? {
            let property: IPropertyDescription = list.GetAt(index)?;
            let Ok(label) = property.GetDisplayName().map(|name| take(name)) else { continue };
            if property.GetCanonicalName().is_ok_and(|name| take(name).starts_with("System.PropGroup.")) {
                heading = Some(label);
                continue;
            }
            let mut key = PROPERTYKEY::default();
            property.GetPropertyKey(&mut key)?;
            let Ok(value) = store.GetValue(&key) else { continue };
            let Ok(value) = property.FormatForDisplay(&value, PDFF_DEFAULT).map(|value| take(value)) else { continue };
            // Windows puts marks for the direction of writing around numbers and dates.
            let value: String = value.chars().filter(|letter| !matches!(letter, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}')).collect();
            if value.trim().is_empty() {
                continue;
            }
            // A heading has no value.
            if let Some(heading) = heading.take() {
                rows.push((heading, String::new()));
            }
            rows.push((label, value));
        }
    }
    Ok(rows)
}

fn account(sid: PSID) -> String {
    let (mut name, mut place) = ([0u16; 256], [0u16; 256]);
    let (mut name_length, mut place_length, mut kind) = (256, 256, 0);
    unsafe {
        if LookupAccountSidW(null(), sid, name.as_mut_ptr(), &mut name_length, place.as_mut_ptr(), &mut place_length, &mut kind) != 0 {
            return text(&name);
        }
        let mut words = null_mut();
        if ConvertSidToStringSidW(sid, &mut words) == 0 {
            return "Unknown account".into();
        }
        let length = (0..).take_while(|&at| *words.add(at) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(words, length));
        LocalFree(words.cast());
        copy
    }
}

fn rights(mask: u32) -> &'static str {
    const FULL: u32 = 0x001f_01ff;
    const CHANGE: u32 = 0x0001_0002;
    const WRITE: u32 = 0x0000_0002;
    const READ: u32 = 0x0000_0001;
    const GENERIC_ALL: u32 = 0x1000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const GENERIC_READ: u32 = 0x8000_0000;
    match mask {
        _ if mask & FULL == FULL || mask & GENERIC_ALL != 0 => "Everything, and can change these permissions",
        _ if mask & CHANGE == CHANGE => "Read, change and delete",
        _ if mask & (WRITE | GENERIC_WRITE) != 0 => "Read and write",
        _ if mask & (READ | GENERIC_READ) != 0 => "Read only",
        _ => "Special permissions",
    }
}

/// The owner, then who can do what.
pub(super) fn access(path: &Path) -> io::Result<(String, Rows)> {
    let (mut owner, mut list, mut holder): (PSID, *mut ACL, PSECURITY_DESCRIPTOR) = (null_mut(), null_mut(), null_mut());
    let name = wide(path);
    let code = unsafe {
        GetNamedSecurityInfoW(name.as_ptr(), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION, &mut owner, null_mut(), &mut list, null_mut(), &mut holder)
    };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let mut found: Vec<(String, bool, u32)> = Vec::new();
    unsafe {
        if list.is_null() {
            found.push(("Everyone".into(), true, u32::MAX));
        } else {
            for index in 0..(*list).AceCount.into() {
                let mut entry = null_mut();
                if GetAce(list, index, &mut entry) == 0 {
                    continue;
                }
                let head = *(entry as *const ACE_HEADER);
                // 0 allows and 1 denies. Entries only for things inside do not count here.
                if head.AceType > 1 || head.AceFlags & 8 != 0 {
                    continue;
                }
                let entry = entry as *const ACCESS_ALLOWED_ACE;
                let who = account((&raw const (*entry).SidStart).cast_mut().cast());
                let (allowed, mask) = (head.AceType == 0, (*entry).Mask);
                match found.iter_mut().find(|(name, allows, _)| *name == who && *allows == allowed) {
                    Some((_, _, all)) => *all |= mask,
                    None => found.push((who, allowed, mask)),
                }
            }
        }
        let owner = if owner.is_null() { "Unknown".into() } else { account(owner) };
        LocalFree(holder);
        let rows = found.into_iter().map(|(who, allowed, mask)| (who, if allowed { rights(mask).into() } else { format!("Denied: {}", rights(mask).to_lowercase()) })).collect();
        Ok((owner, rows))
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Signature {
    Missing,
    Valid(String),
    /// The file was changed, or the signer is not trusted here.
    Bad(String),
}

/// Checks the signature inside an app. Nothing is asked from the internet.
pub(super) fn signature(path: &Path) -> Signature {
    const NO_SIGNATURE: i32 = 0x800B_0100_u32 as i32;
    const UNKNOWN_KIND: [i32; 2] = [0x800B_0001_u32 as i32, 0x800B_0003_u32 as i32];
    const CHANGED: i32 = 0x8009_6010_u32 as i32;
    let name = wide(path);
    unsafe {
        let mut file = WINTRUST_FILE_INFO { cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32, pcwszFilePath: name.as_ptr(), ..zeroed() };
        let mut ask = WINTRUST_DATA {
            cbStruct: size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_NONE,
            dwUnionChoice: WTD_CHOICE_FILE,
            dwStateAction: WTD_STATEACTION_VERIFY,
            dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
            ..zeroed()
        };
        ask.Anonymous.pFile = &mut file;
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let code = WinVerifyTrust(null_mut(), &mut action, (&raw mut ask).cast());
        let mut signer = [0u16; 256];
        let data = WTHelperProvDataFromStateData(ask.hWVTStateData);
        if !data.is_null() {
            let first = WTHelperGetProvSignerFromChain(data, 0, 0, 0);
            let certificate = if first.is_null() { null_mut() } else { WTHelperGetProvCertFromChain(first, 0) };
            if !certificate.is_null() {
                CertGetNameStringW((*certificate).pCert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, null(), signer.as_mut_ptr(), signer.len() as u32);
            }
        }
        ask.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(null_mut(), &mut action, (&raw mut ask).cast());
        match code {
            0 => Signature::Valid(text(&signer)),
            NO_SIGNATURE => Signature::Missing,
            code if UNKNOWN_KIND.contains(&code) => Signature::Missing,
            CHANGED => Signature::Bad("The file was changed after it was signed. Do not open it.".into()),
            _ => Signature::Bad(match text(&signer) {
                signer if signer.is_empty() => "Windows does not trust the signature.".into(),
                signer => format!("Signed by {signer}, but Windows does not trust this signature."),
            }),
        }
    }
}

struct Md5(BCRYPT_HASH_HANDLE);

impl Md5 {
    fn new() -> io::Result<Self> {
        let mut hash = null_mut();
        match unsafe { BCryptCreateHash(BCRYPT_MD5_ALG_HANDLE, &mut hash, null_mut(), 0, null(), 0, 0) } {
            0 => Ok(Self(hash)),
            code => Err(io::Error::other(format!("MD5 is not available ({code:#x})"))),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        unsafe { BCryptHashData(self.0, bytes.as_ptr(), bytes.len() as u32, 0) };
    }

    fn finish(self) -> [u8; 16] {
        let mut sum = [0; 16];
        unsafe { BCryptFinishHash(self.0, sum.as_mut_ptr(), 16, 0) };
        sum
    }
}

impl Drop for Md5 {
    fn drop(&mut self) {
        unsafe { BCryptDestroyHash(self.0) };
    }
}

/// All checksums in one pass. None after a cancel.
pub(super) fn checksums(path: &Path, cancel: &AtomicBool, mut progress: impl FnMut(f32)) -> io::Result<Option<Rows>> {
    use sha2::Digest;
    let mut file = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE).open(path)?;
    let total = file.metadata()?.len().max(1);
    let (mut sha256, mut sha1, mut md5, mut crc) = (sha2::Sha256::new(), sha1::Sha1::new(), Md5::new()?, crc32fast::Hasher::new());
    let mut buffer = vec![0; 1 << 20];
    let mut done = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let part = &buffer[..count];
        // The slowest one runs beside the others.
        std::thread::scope(|scope| {
            scope.spawn(|| sha256.update(part));
            sha1.update(part);
            md5.update(part);
            crc.update(part);
        });
        done += count as u64;
        progress(done as f32 / total as f32);
    }
    let hex = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    Ok(Some(vec![
        ("SHA-256".into(), hex(&sha256.finalize())),
        ("SHA-1".into(), hex(&sha1.finalize())),
        ("MD5".into(), hex(&md5.finish())),
        ("CRC-32".into(), format!("{:08x}", crc.finalize())),
    ]))
}

pub(super) const KINDS: [&str; 7] = ["Pictures", "Videos", "Music", "Documents", "Archives", "Apps", "Other files"];

fn kind(name: &str) -> usize {
    let extension = name.rsplit_once('.').map(|(_, end)| end.to_ascii_lowercase()).unwrap_or_default();
    match extension.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "heic" | "tif" | "tiff" | "svg" | "raw" | "cr2" | "nef" | "arw" | "dng" | "ico" | "avif" | "psd" => 0,
        "mp4" | "mkv" | "mov" | "avi" | "wmv" | "webm" | "m4v" | "mpg" | "mpeg" | "3gp" => 1,
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "opus" | "wma" => 2,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "csv" | "rtf" | "odt" | "ods" | "odp" | "epub" => 3,
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "iso" | "cab" => 4,
        "exe" | "msi" | "dll" | "sys" | "msix" | "appx" => 5,
        _ => 6,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Count {
    pub bytes: u64,
    pub on_disk: u64,
    pub files: u64,
    pub folders: u64,
    /// Bytes of each kind.
    pub kinds: [u64; KINDS.len()],
    /// Folders that Windows did not let us read.
    pub closed: u64,
}

impl Count {
    pub fn add_file(&mut self, name: &str, bytes: u64, on_disk: u64) {
        self.files += 1;
        self.bytes += bytes;
        self.on_disk += on_disk;
        self.kinds[kind(name)] += bytes;
    }
}

/// Adds everything inside a folder. Links to other places are not followed. False after a cancel.
pub(super) fn count_folder(root: &Path, count: &mut Count, cancel: &AtomicBool, mut progress: impl FnMut(&Count)) -> bool {
    let mut pending = vec![root.to_owned()];
    let mut buffer = vec![0u64; 8 * 1024];
    while let Some(folder) = pending.pop() {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let opened = fs::OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&folder);
        let Ok(handle) = opened else {
            count.closed += 1;
            continue;
        };
        let mut class = FileFullDirectoryRestartInfo;
        // One question to Windows brings names, sizes and the space on the drive of many files.
        while unsafe { GetFileInformationByHandleEx(handle.as_raw_handle(), class, buffer.as_mut_ptr().cast(), (buffer.len() * 8) as u32) } != 0 {
            class = FileFullDirectoryInfo;
            let mut at = 0usize;
            loop {
                let (entry, name) = unsafe {
                    let entry = &*buffer.as_ptr().cast::<u8>().add(at).cast::<FILE_FULL_DIR_INFO>();
                    let name = std::slice::from_raw_parts((&raw const entry.FileName).cast::<u16>(), entry.FileNameLength as usize / 2);
                    (entry, String::from_utf16_lossy(name))
                };
                // For a link this field holds its kind.
                let link = entry.FileAttributes & REPARSE != 0 && entry.EaSize & SURROGATE != 0;
                if entry.FileAttributes & DIRECTORY == 0 {
                    count.add_file(&name, entry.EndOfFile.max(0) as u64, entry.AllocationSize.max(0) as u64);
                } else if name != "." && name != ".." {
                    count.folders += 1;
                    if !link {
                        pending.push(folder.join(name));
                    }
                }
                if entry.NextEntryOffset == 0 {
                    break;
                }
                at += entry.NextEntryOffset as usize;
            }
        }
        progress(count);
    }
    true
}

pub(super) fn link_target(path: &Path) -> Option<PathBuf> {
    fs::symlink_metadata(path).ok().filter(|data| data.file_attributes() & REPARSE != 0).and_then(|_| fs::read_link(path).ok())
}
