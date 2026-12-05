use std::path::Path;

use memchr::memmem::Finder;
use velocity_core::{VelocityError, VelocityResult};

pub(crate) enum Term {
    Name {
        finder: Finder<'static>,
        quoted: bool,
    },
    Path(Finder<'static>),
    Scope(String),
    Extension(Vec<String>),
    Kind {
        directory: bool,
    },
}

impl Term {
    pub(crate) fn scope(path: &Path) -> VelocityResult<Self> {
        if !path.is_absolute() || path.components().any(|part| part == std::path::Component::ParentDir) {
            return Err(VelocityError::InvalidQuery("Choose an absolute project folder".into()));
        }
        let mut key = crate::folder::path_key(path);
        if !key.ends_with('/') { key.push('/'); }
        Ok(Self::Scope(key))
    }
    pub(crate) fn parse(text: &str) -> VelocityResult<Vec<Self>> {
        let mut terms = Vec::new();
        let mut token = String::new();
        let mut quoted = false;
        let mut was_quoted = false;
        let mut operator = false;
        for ch in text.chars().chain(Some(' ')) {
            match ch {
                '"' => {
                    quoted = !quoted;
                    was_quoted = true;
                }
                ch if ch.is_whitespace() && !quoted => {
                    if !token.is_empty() {
                        terms.push(Self::from_token(&token, operator, was_quoted)?);
                        token.clear();
                        operator = false;
                    }
                    was_quoted = false;
                }
                ch => {
                    if !quoted && matches!(ch, ':' | '!' | '|' | '<' | '>' | '*' | '?') {
                        operator = true;
                    }
                    token.push(ch);
                }
            }
        }
        if quoted {
            return Err(VelocityError::InvalidQuery(
                "Close the quoted phrase".into(),
            ));
        }
        Ok(terms)
    }

    fn from_token(token: &str, operator: bool, quoted: bool) -> VelocityResult<Self> {
        let key = token.to_lowercase();
        if operator {
            if let Some(extension) = key.strip_prefix("ext:") {
                let extensions = extension
                    .split(';')
                    .map(|extension| extension.strip_prefix('.').unwrap_or(extension));
                if extensions.clone().all(|extension| {
                    !extension.is_empty() && extension.chars().all(char::is_alphanumeric)
                }) {
                    return Ok(Self::Extension(extensions.map(str::to_owned).collect()));
                }
                return Err(VelocityError::InvalidQuery(
                    "Use ext:pdf or a list such as ext:pdf;docx".into(),
                ));
            }
            match key.as_str() {
                "file:" => return Ok(Self::Kind { directory: false }),
                "folder:" => return Ok(Self::Kind { directory: true }),
                _ => {}
            }
            let drive_path = matches!(key.as_bytes(), [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic());
            if !drive_path || key[2..].contains([':', '!', '|', '<', '>', '*', '?']) {
                return Err(VelocityError::InvalidQuery(format!(
                    "Unsupported search expression: {token}"
                )));
            }
        }
        if key.contains(['/', '\\']) {
            Ok(Self::Path(
                Finder::new(key.replace('\\', "/").as_bytes()).into_owned(),
            ))
        } else {
            Ok(Self::Name {
                finder: Finder::new(key.as_bytes()).into_owned(),
                quoted,
            })
        }
    }

    pub(crate) fn matches(&self, name_key: &str, path_key: &str, is_directory: bool) -> bool {
        match self {
            Self::Name { finder, .. } => finder.find(name_key.as_bytes()).is_some(),
            Self::Path(term) => term.find(path_key.as_bytes()).is_some(),
            Self::Scope(prefix) => path_key.starts_with(prefix),
            Self::Extension(extensions) => {
                !is_directory
                    && name_key.rsplit_once('.').is_some_and(|(stem, ext)| {
                        !stem.is_empty() && extensions.iter().any(|term| ext == term)
                    })
            }
            Self::Kind { directory } => is_directory == *directory,
        }
    }

    #[cfg(windows)]
    pub(crate) fn matches_previous_name(
        &self,
        old_name: &str,
        current_name: &str,
        current_path: &str,
    ) -> bool {
        let name = if matches!(self, Self::Name { .. }) {
            old_name
        } else {
            current_name
        };
        self.matches(name, current_path, false)
    }
}
