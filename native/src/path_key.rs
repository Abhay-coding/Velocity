use std::{cmp::Ordering, sync::Arc};

use memchr::memmem::Finder;

/// Folder walks already share each raw parent path. Share its normalized
/// prefix too, while retaining the existing representation for NTFS.
#[derive(Debug)]
pub(crate) enum PathKey {
    Full(Box<str>),
    Shared(Arc<str>),
}

impl PathKey {
    pub(crate) fn directory_and_name<'a>(&'a self, name: &'a str) -> (&'a str, &'a str) {
        match self {
            Self::Full(path) => split(path),
            Self::Shared(parent) => (parent, name),
        }
    }

    pub(crate) fn starts_with(&self, prefix: &str) -> bool {
        debug_assert!(prefix.ends_with('/'));
        match self {
            Self::Full(path) => path.starts_with(prefix),
            Self::Shared(parent) => parent.starts_with(prefix),
        }
    }

    pub(crate) fn contains(&self, name: &str, finder: &Finder<'_>) -> bool {
        match self {
            Self::Full(path) => finder.find(path.as_bytes()).is_some(),
            Self::Shared(parent) => crosses(parent, name, finder),
        }
    }

    pub(crate) fn compare(&self, name: &str, other: &Self, other_name: &str) -> Ordering {
        match (self, other) {
            (Self::Full(left), Self::Full(right)) => left.cmp(right),
            (Self::Shared(left), Self::Shared(right)) if Arc::ptr_eq(left, right) => {
                name.cmp(other_name)
            }
            _ => {
                let (left, left_suffix) = self.parts(name);
                let (right, right_suffix) = other.parts(other_name);
                // Whole blocks compare much faster than single bytes, and paths share long beginnings.
                let same = left.len().min(right.len());
                let (left, right) = (left.as_bytes(), right.as_bytes());
                left[..same].cmp(&right[..same]).then_with(|| {
                    left[same..].iter().chain(left_suffix.as_bytes()).cmp(right[same..].iter().chain(right_suffix.as_bytes()))
                })
            }
        }
    }

    fn parts<'a>(&'a self, name: &'a str) -> (&'a str, &'a str) {
        match self {
            Self::Full(path) => (path, ""),
            Self::Shared(parent) => (parent, name),
        }
    }
}

/// Whether a folder and the name in it hold a path term together.
pub(crate) fn crosses(parent: &str, name: &str, finder: &Finder<'_>) -> bool {
    if finder.find(parent.as_bytes()).is_some() {
        return true;
    }
    // A path term has a separator. If it crosses into the filename,
    // its last separator must coincide with the parent boundary.
    let needle = finder.needle();
    let Some(boundary) = memchr::memrchr(b'/', needle).map(|index| index + 1) else {
        return false;
    };
    parent.as_bytes().ends_with(&needle[..boundary]) && name.as_bytes().starts_with(&needle[boundary..])
}

pub(crate) fn split(path: &str) -> (&str, &str) {
    path.split_at(path.rfind('/').map_or(0, |index| index + 1))
}
