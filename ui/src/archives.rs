use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
};

mod browse;
mod disc;
pub(crate) mod edit;
mod formats;
pub(crate) mod index;
mod names;
pub(crate) mod pack;
mod secret;
mod zipfile;
pub(crate) use formats::{opens, recognises};
pub(crate) use secret::Secret;
pub(crate) use zipfile::small as small_zip;

pub(crate) fn valid_filename(name: &str) -> bool {
    !name.contains(['/', '\\']) && browse::safe_name(name)
}
mod engines;
mod system_reader;
pub(crate) mod tree;
pub(crate) mod unpack;
/// Files that were taken out of an archive wait in folders with this name.
pub(crate) const HOLD: &str = "velocity-open-";

thread_local! {
    static OPEN: RefCell<Option<Opener>> = const { RefCell::new(None) };
}

type Opener = Rc<dyn Fn(PathBuf, Option<String>)>;

/// Archives open in a tab of the main window, with one of their files selected when it has a name.
pub(crate) fn open_with(open: impl Fn(PathBuf, Option<String>) + 'static) {
    OPEN.with_borrow_mut(|slot| *slot = Some(Rc::new(open)));
}

pub(crate) fn open(path: PathBuf, member: Option<String>) {
    if let Some(open) = OPEN.with_borrow(Clone::clone) {
        open(path, member);
    }
}

/// The path that stands for a place in an archive, such as `D:\old.zip\docs\letter.txt`.
pub(crate) fn shown(archive: &Path, inside: &str) -> PathBuf {
    inside.split('/').filter(|name| !name.is_empty()).fold(archive.to_owned(), |path, name| path.join(name))
}

pub(crate) fn supports(path: &Path) -> bool {
    formats::by_name(path).is_some()
}
