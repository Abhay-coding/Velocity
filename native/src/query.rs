use std::path::Path;

use memchr::memmem::Finder;
use velocity_core::{
    date_filter::DateRange,
    query_syntax::{tokenize, Operator, Token},
    VelocityError, VelocityResult,
};

pub(crate) enum Term {
    Name {
        finder: Finder<'static>,
        quoted: bool,
    },
    Path(Finder<'static>),
    Scope(String),
    Folder(String),
    Exclude(Finder<'static>),
    Modified(DateRange),
    Extension(Vec<String>),
    Kind {
        directory: bool,
    },
}

impl Term {
    pub(crate) fn scope(path: &Path) -> VelocityResult<Self> {
        if !path.is_absolute()
            || path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        {
            return Err(VelocityError::InvalidQuery(
                "Choose an absolute project folder".into(),
            ));
        }
        let mut key = crate::folder::path_key(path);
        if !key.ends_with('/') {
            key.push('/');
        }
        Ok(Self::Scope(key))
    }
    pub(crate) fn parse(text: &str) -> VelocityResult<Vec<Self>> {
        let (tokens, quoted) = tokenize(text);
        if quoted {
            return Err(VelocityError::InvalidQuery(
                "Close the quoted phrase".into(),
            ));
        }
        tokens.iter().map(Self::from_token).collect()
    }

    fn from_token(token: &Token) -> VelocityResult<Self> {
        if let Some((operator, argument)) = token.filter() {
            let argument = argument.to_lowercase();
            match operator {
                Operator::Extension => {
                    let extensions = argument
                        .split(';')
                        .map(|extension| extension.strip_prefix('.').unwrap_or(extension));
                    if extensions.clone().all(|extension| {
                        !extension.is_empty() && extension.chars().all(char::is_alphanumeric)
                    }) {
                        return Ok(Self::Extension(extensions.map(str::to_owned).collect()));
                    }
                }
                Operator::Folder if Path::new(&argument).is_absolute() => {
                    return Self::scope(Path::new(&argument));
                }
                Operator::Folder
                    if !argument.is_empty()
                        && !argument.contains(['/', '\\', ':', '*', '?'])
                        && !matches!(argument.as_str(), "." | "..") =>
                {
                    return Ok(Self::Folder(argument))
                }
                Operator::Exclude if !argument.is_empty() => {
                    return Ok(Self::Exclude(Finder::new(argument.as_bytes()).into_owned()));
                }
                Operator::Modified => {
                    if let Some(dates) = DateRange::parse(&argument) {
                        return Ok(Self::Modified(dates));
                    }
                }
                Operator::Files if argument.is_empty() => {
                    return Ok(Self::Kind { directory: false })
                }
                Operator::Folders if argument.is_empty() => {
                    return Ok(Self::Kind { directory: true })
                }
                _ => {}
            }
            return Err(VelocityError::InvalidQuery(operator.instruction().into()));
        }
        let key = token.text.to_lowercase();
        if token.operator {
            let drive_path = matches!(key.as_bytes(), [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic());
            if !drive_path || key[2..].contains([':', '!', '|', '<', '>', '*', '?']) {
                return Err(VelocityError::InvalidQuery(format!(
                    "Unsupported search expression: {}",
                    token.text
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
                quoted: token.quoted,
            })
        }
    }

    pub(crate) fn matches(&self, name_key: &str, path_key: &str, is_directory: bool) -> bool {
        match self {
            Self::Name { finder, .. } => finder.find(name_key.as_bytes()).is_some(),
            Self::Path(term) => term.find(path_key.as_bytes()).is_some(),
            Self::Scope(prefix) => path_key.starts_with(prefix),
            Self::Folder(name) => path_key
                .rsplit_once('/')
                .is_some_and(|(parent, _)| parent.split('/').any(|component| component == name)),
            Self::Exclude(term) => term.find(name_key.as_bytes()).is_none(),
            Self::Modified(_) => true, // Checked against live metadata after the index filters.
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
