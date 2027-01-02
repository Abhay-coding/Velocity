//! Velocity in the Start menu and on the desktop, so that it can be found again after it was closed.
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use slint::ComponentHandle;
use windows::{
    core::{Interface, HSTRING},
    Win32::{
        System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ},
        UI::Shell::{IShellLinkW, ShellLink, SLGP_RAWPATH},
    },
};

use crate::{options, shell_windows::Apartment, SearchBar, SettingsDesk};

const FILE: &str = "Velocity.lnk";
/// Windows shows this text on the icon. It also tells our icons from those of other apps.
const NOTE: &str = "Find, preview and manage your files with Velocity";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Spot {
    Start,
    Desktop,
}

impl Spot {
    #[cfg(not(test))]
    fn folder(self) -> Result<PathBuf> {
        use windows::Win32::{
            Foundation::HANDLE,
            System::Com::CoTaskMemFree,
            UI::Shell::{FOLDERID_Desktop, FOLDERID_Programs, SHGetKnownFolderPath, KF_FLAG_DEFAULT},
        };
        let id = match self {
            Self::Start => FOLDERID_Programs,
            Self::Desktop => FOLDERID_Desktop,
        };
        // The shell owns the path until it is freed.
        unsafe {
            let name = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, HANDLE::default())?;
            let path = name.to_string().map(PathBuf::from);
            CoTaskMemFree(Some(name.0.cast()));
            Ok(path?)
        }
    }

    /// Tests never see the real Start menu or desktop.
    #[cfg(test)]
    fn folder(self) -> Result<PathBuf> {
        let root = tests::ROOM.with_borrow(Clone::clone).context("This test has no Start menu")?;
        Ok(root.join(if self == Self::Start { "Start" } else { "Desktop" }))
    }
}

struct Icon {
    link: PathBuf,
    exe: PathBuf,
}

/// Where an icon leads, and whether Velocity made it.
struct Lead {
    target: PathBuf,
    ours: bool,
}

/// The full name. Windows can hand out a short one, such as `C:\Users\SOMEON~1`.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

fn same(one: &Path, other: &Path) -> bool {
    real(one).as_os_str().eq_ignore_ascii_case(real(other).as_os_str())
}

impl Icon {
    fn at(spot: Spot) -> Result<Self> {
        Ok(Self { link: spot.folder()?.join(FILE), exe: std::env::current_exe()? })
    }

    fn lead(&self) -> Option<Lead> {
        if !self.link.is_file() {
            return None;
        }
        let _apartment = Apartment::enter().ok()?;
        let (mut target, mut note) = ([0u16; 1024], [0u16; 256]);
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(self.link.as_os_str()), STGM_READ).ok()?;
            link.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).ok()?;
            link.GetDescription(&mut note).ok()?;
        }
        let text = |units: &[u16]| String::from_utf16_lossy(units.split(|unit| *unit == 0).next().unwrap_or_default());
        Some(Lead { target: text(&target).into(), ours: text(&note) == NOTE })
    }

    fn on(&self) -> bool {
        self.lead().is_some_and(|lead| same(&lead.target, &self.exe))
    }

    /// Made by Velocity, or by hand for this copy.
    fn may_change(&self) -> bool {
        self.lead().is_some_and(|lead| lead.ours || same(&lead.target, &self.exe))
    }

    fn write(&self) -> Result<()> {
        let _apartment = Apartment::enter()?;
        let home = self.exe.parent().context("Velocity has no folder")?;
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(self.exe.as_os_str()))?;
            link.SetWorkingDirectory(&HSTRING::from(home.as_os_str()))?;
            link.SetDescription(&HSTRING::from(NOTE))?;
            link.cast::<IPersistFile>()?.Save(&HSTRING::from(self.link.as_os_str()), true)?;
        }
        Ok(())
    }

    fn turn(&self, on: bool) -> Result<()> {
        let change = self.may_change();
        if on {
            if self.link.exists() && !change {
                bail!("Another app already has an icon named Velocity there.");
            }
            self.write()
        } else if change {
            Ok(std::fs::remove_file(&self.link)?)
        } else {
            Ok(())
        }
    }

    /// Velocity is portable, so its file can move.
    fn repair(&self) -> Result<()> {
        match self.lead() {
            Some(lead) if lead.ours && !lead.target.is_file() => self.write(),
            _ => Ok(()),
        }
    }

    /// For the first start. Whatever has this name already stays.
    fn add(&self) -> Result<()> {
        if self.link.exists() {
            Ok(())
        } else {
            self.write()
        }
    }
}

/// Where the icons that Velocity made lead.
pub(crate) fn leads() -> Vec<PathBuf> {
    let lead = |spot| Icon::at(spot).ok()?.lead().filter(|lead| lead.ours).map(|lead| lead.target);
    [Spot::Start, Spot::Desktop].into_iter().filter_map(lead).collect()
}

/// By the name that is written into the program.
pub(crate) fn is_velocity(exe: &Path) -> bool {
    told(exe, "ProductName").is_some_and(|name| name == "Velocity Search")
}

/// What a program calls itself, such as "Google Chrome".
pub(crate) fn described(exe: &Path) -> Option<String> {
    told(exe, "FileDescription").map(|name| name.trim().to_owned()).filter(|name| !name.is_empty())
}

fn told(exe: &Path, what: &str) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    let name: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let size = GetFileVersionInfoSizeW(name.as_ptr(), std::ptr::null_mut());
        let mut data = vec![0u32; (size as usize).div_ceil(4)];
        if size == 0 || GetFileVersionInfoW(name.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let ask = |place: &str| {
            let place: Vec<u16> = place.encode_utf16().chain([0]).collect();
            let (mut found, mut length) = (std::ptr::null_mut(), 0);
            (VerQueryValueW(data.as_ptr().cast(), place.as_ptr(), &mut found, &mut length) != 0 && !found.is_null()).then_some((found, length as usize))
        };
        let read = |language: &str| {
            // The length counts letters, with the zero at the end.
            let (text, length) = ask(&format!(r"\StringFileInfo\{language}\{what}"))?;
            Some(String::from_utf16_lossy(std::slice::from_raw_parts(text.cast(), length)).trim_end_matches('\0').to_owned())
        };
        read("040904b0").or_else(|| {
            let (first, _) = ask(r"\VarFileInfo\Translation").filter(|(_, bytes)| *bytes >= 4)?;
            let [language, letters] = first.cast::<[u16; 2]>().read_unaligned();
            read(&format!("{language:04x}{letters:04x}"))
        })
    }
}

/// Programs that are opened inside a ZIP run from a folder that Windows empties.
fn passing(exe: &Path, temporary: &Path) -> bool {
    real(exe).starts_with(real(temporary))
}

/// Call once at the start. An installed Velocity already has an icon from its setup.
pub(crate) fn begin(portable: bool) {
    let add = portable && !cfg!(feature = "desktop-acceptance") && !options::has_icon();
    std::thread::spawn(move || {
        for spot in [Spot::Start, Spot::Desktop] {
            if let Err(error) = Icon::at(spot).and_then(|icon| icon.repair()) {
                tracing::warn!(%error, ?spot, "Could not repair the icon");
            }
        }
        if !add {
            return;
        }
        let added = Icon::at(Spot::Start).and_then(|icon| {
            let stays = !passing(&icon.exe, &std::env::temp_dir());
            if stays {
                icon.add()?;
            }
            Ok(stays)
        });
        match added {
            // Once is enough: an icon that someone deletes stays away.
            Ok(true) => drop(slint::invoke_from_event_loop(options::set_has_icon)),
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, "Could not add Velocity to the Start menu"),
        }
    });
}

/// The uninstaller calls this. Another copy keeps its icons.
pub(crate) fn uninstall() {
    for icon in [Spot::Start, Spot::Desktop].into_iter().filter_map(|spot| Icon::at(spot).ok()) {
        if icon.on() {
            let _ = icon.turn(false);
        }
    }
}

pub(crate) fn paint(ui: &SearchBar) {
    let on = |spot| Icon::at(spot).is_ok_and(|icon| icon.on());
    let sheet = ui.global::<SettingsDesk>();
    sheet.set_in_start_menu(on(Spot::Start));
    sheet.set_on_desktop(on(Spot::Desktop));
}

pub(crate) fn wire(ui: &SearchBar) {
    let weak = ui.as_weak();
    ui.global::<SettingsDesk>().on_place_icon(move |desktop, on| {
        let Some(ui) = weak.upgrade() else { return };
        let spot = if desktop { Spot::Desktop } else { Spot::Start };
        let done = Icon::at(spot).and_then(|icon| icon.turn(on));
        if done.is_ok() && !desktop {
            options::set_has_icon();
        }
        paint(&ui);
        ui.global::<SettingsDesk>().set_problem(done.err().map(|error| format!("The icon did not change. {error:#}")).unwrap_or_default().into());
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;

    use super::*;

    thread_local! {
        /// Stands in for the folders of Windows.
        pub(crate) static ROOM: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    fn copies() -> (tempfile::TempDir, impl Fn(&str) -> Icon) {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().to_owned();
        (folder, move |name: &str| {
            let exe = root.join(name).join("Velocity-Windows-x64.exe");
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::write(&exe, "").unwrap();
            Icon { link: root.join(FILE), exe }
        })
    }

    #[test]
    fn an_icon_comes_and_goes() {
        let (_folder, copy) = copies();
        let icon = copy("Größe पत्र app");
        assert!(!icon.on());
        icon.turn(false).unwrap();
        icon.turn(true).unwrap();
        icon.turn(true).unwrap();
        assert!(icon.on() && icon.lead().unwrap().ours);
        icon.turn(false).unwrap();
        assert!(!icon.on() && !icon.link.exists());
    }

    #[test]
    fn an_icon_follows_a_moved_velocity_and_a_second_copy_does_not_take_it() {
        let (_folder, copy) = copies();
        let (first, second) = (copy("one"), copy("two"));
        second.repair().unwrap();
        assert!(!second.link.exists(), "A repair adds nothing");
        first.add().unwrap();
        second.repair().unwrap();
        second.add().unwrap();
        assert!(first.on() && !second.on());
        std::fs::remove_file(&first.exe).unwrap();
        second.repair().unwrap();
        assert!(second.on() && !first.on());
        // The switch in Settings is a clear wish, so there it moves to this copy.
        std::fs::write(&first.exe, "").unwrap();
        first.turn(true).unwrap();
        assert!(first.on());
    }

    #[test]
    fn the_icon_of_another_app_stays() {
        let (folder, copy) = copies();
        let icon = copy("one");
        let other = folder.path().join("Another Velocity.exe");
        std::fs::write(&other, "").unwrap();
        crate::preview::shell_picture::make_shortcut(&icon.link, &other, None);
        let before = std::fs::read(&icon.link).unwrap();
        icon.add().unwrap();
        icon.repair().unwrap();
        icon.turn(false).unwrap();
        assert!(icon.turn(true).unwrap_err().to_string().contains("Another app"));
        std::fs::remove_file(&other).unwrap();
        icon.repair().unwrap();
        assert!(!icon.on() && std::fs::read(&icon.link).unwrap() == before);
    }

    #[test]
    fn a_folder_that_windows_empties_gets_no_icon() {
        let folder = tempfile::tempdir().unwrap();
        let inside = folder.path().join("Temp1_Velocity.zip");
        std::fs::create_dir(&inside).unwrap();
        std::fs::write(inside.join("Velocity.exe"), "").unwrap();
        assert!(passing(&inside.join("Velocity.exe"), folder.path()));
        assert!(!passing(Path::new("C:/Apps/Velocity.exe"), folder.path()));
    }
}
