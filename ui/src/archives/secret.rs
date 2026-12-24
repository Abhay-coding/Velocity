//! A password that stays in memory only as long as something uses it.
use std::sync::{Arc, OnceLock};

use windows_sys::Win32::Globalization::{CP_ACP, CP_OEMCP};
use zeroize::Zeroizing;

use super::names::encode;

/// Copies share one text. It is overwritten when the last copy goes.
#[derive(Clone, Default)]
pub(crate) struct Secret(Option<Arc<Inner>>);

struct Inner {
    text: Zeroizing<String>,
    /// 7z keys take a moment to work out. The reader keeps them with the password.
    seven: OnceLock<sevenz_rust2::Password>,
    zip: OnceLock<Vec<Zeroizing<Vec<u8>>>>,
}

impl Secret {
    pub fn new(text: &str) -> Self {
        Self((!text.is_empty()).then(|| Arc::new(Inner { text: Zeroizing::new(text.to_owned()), seven: OnceLock::new(), zip: OnceLock::new() })))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    pub(super) fn bytes(&self) -> Option<&[u8]> {
        self.0.as_ref().map(|inner| inner.text.as_bytes())
    }

    /// ZIP never said how to write the letters of a password, so programs disagree. ASCII is the same everywhere.
    pub(super) fn zip(&self) -> &[Zeroizing<Vec<u8>>] {
        self.0.as_ref().map_or(&[], |inner| {
            inner.zip.get_or_init(|| {
                let mut ways = vec![Zeroizing::new(inner.text.as_bytes().to_vec())];
                for page in [CP_ACP, CP_OEMCP] {
                    let bytes = Zeroizing::new(encode(&inner.text, page));
                    if !ways.contains(&bytes) {
                        ways.push(bytes);
                    }
                }
                ways
            })
        })
    }

    pub(super) fn seven(&self) -> sevenz_rust2::Password {
        self.0.as_ref().map_or_else(sevenz_rust2::Password::empty, |inner| {
            inner.seven.get_or_init(|| sevenz_rust2::Password::new(&inner.text)).clone()
        })
    }
}

/// Never shows the text, also not in a log.
impl std::fmt::Debug for Secret {
    fn fmt(&self, form: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        form.write_str(if self.is_empty() { "No password" } else { "Password" })
    }
}
