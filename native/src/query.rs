use std::path::Path;

use memchr::memmem::Finder;
use velocity_core::{
    date_filter::DateRange,
    file_kind::FileKind,
    index_provider::Ranking,
    query_syntax::{tokenize, Operator, Token},
    size_filter::SizeRange,
    VelocityError, VelocityResult,
};
use crate::Entry;

pub(crate) enum Term {
    Name {
        finder: Finder<'static>,
        quoted: bool,
    },
    Path(Finder<'static>),
    /// The entry is inside one of these folders.
    Scope(Vec<String>),
    Folder(String),
    Exclude(Finder<'static>),
    /// Index times from the first value up to, but not including, the second.
    Modified(u64, u64),
    Size(SizeRange),
    Extension(Vec<String>),
    Type {
        extensions: Vec<&'static str>,
        folders: bool,
    },
    Kind {
        directory: bool,
    },
}

impl Term {
    pub(crate) fn scope(path: &Path) -> VelocityResult<Self> {
        Self::scopes([path])
    }

    pub(crate) fn scopes<'a>(paths: impl IntoIterator<Item = &'a Path>) -> VelocityResult<Self> {
        paths.into_iter().map(Self::scope_key).collect::<VelocityResult<_>>().map(Self::Scope)
    }

    fn scope_key(path: &Path) -> VelocityResult<String> {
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
        Ok(key)
    }

    pub(crate) fn parse(text: &str) -> VelocityResult<Vec<Self>> {
        let (tokens, quoted) = tokenize(text);
        if quoted {
            return Err(VelocityError::InvalidQuery(
                "Close the quoted phrase".into(),
            ));
        }
        tokens.iter().filter_map(|token| Self::from_token(token).transpose()).collect()
    }

    /// The order named by the last `sort:` in the query.
    pub(crate) fn ranking(text: &str) -> Option<Ranking> {
        tokenize(text).0.iter().rev().find_map(|token| match token.filter() {
            Some((Operator::Sort, argument)) => Ranking::parse(argument),
            _ => None,
        })
    }

    pub(crate) fn wants_content(text: &str) -> bool {
        tokenize(text).0.iter().any(|token| matches!(token.filter(), Some((Operator::Content, _))))
    }

    fn from_token(token: &Token) -> VelocityResult<Option<Self>> {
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
                        return Ok(Some(Self::Extension(extensions.map(str::to_owned).collect())));
                    }
                }
                Operator::Folder if Path::new(&argument).is_absolute() => {
                    return Self::scope(Path::new(&argument)).map(Some);
                }
                Operator::Folder
                    if !argument.is_empty()
                        && !argument.contains(['/', '\\', ':', '*', '?'])
                        && !matches!(argument.as_str(), "." | "..") =>
                {
                    return Ok(Some(Self::Folder(argument)))
                }
                Operator::Exclude if !argument.is_empty() => {
                    return Ok(Some(Self::Exclude(Finder::new(argument.as_bytes()).into_owned())));
                }
                Operator::Modified => {
                    if let Some(dates) = DateRange::resolve(&argument, chrono::Local::now().date_naive()) {
                        let (from, end) = dates.unix_seconds();
                        return Ok(Some(Self::Modified(crate::index_time(from), crate::index_time(end))));
                    }
                }
                Operator::Size => {
                    if let Some(range) = SizeRange::parse(&argument) {
                        return Ok(Some(Self::Size(range)));
                    }
                }
                Operator::Type => {
                    if let Some(kinds) = FileKind::parse_list(&argument) {
                        return Ok(Some(Self::Type {
                            extensions: kinds.iter().flat_map(|kind| kind.extensions()).copied().collect(),
                            folders: kinds.contains(&FileKind::Folder),
                        }));
                    }
                }
                // These choose an order and look inside files. Neither tests an entry.
                Operator::Sort if Ranking::parse(&argument).is_some() => return Ok(None),
                Operator::Content if !argument.trim().is_empty() => return Ok(None),
                Operator::Files if argument.is_empty() => {
                    return Ok(Some(Self::Kind { directory: false }))
                }
                Operator::Folders if argument.is_empty() => {
                    return Ok(Some(Self::Kind { directory: true }))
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
            Ok(Some(Self::Path(
                Finder::new(key.replace('\\', "/").as_bytes()).into_owned(),
            )))
        } else {
            Ok(Some(Self::Name {
                finder: Finder::new(key.as_bytes()).into_owned(),
                quoted: token.quoted,
            }))
        }
    }

    /// False when the name alone rules the entry out.
    pub(crate) fn allows_name(&self, name: &str) -> bool {
        match self {
            Self::Name { finder, .. } => finder.find(name.as_bytes()).is_some(),
            Self::Exclude(term) => term.find(name.as_bytes()).is_none(),
            Self::Extension(extensions) => has_extension(name, extensions),
            Self::Type { extensions, folders: false } => has_extension(name, extensions),
            _ => true,
        }
    }

    /// True when `allows_name` is the whole answer.
    pub(crate) fn only_name(&self) -> bool {
        matches!(self, Self::Name { .. } | Self::Exclude(_))
    }

    pub(crate) fn uses_metadata(&self) -> bool {
        matches!(self, Self::Modified(..) | Self::Size(_))
    }

    /// `name_key` is the entry's own lowercase name.
    pub(crate) fn matches(&self, entry: &Entry, name_key: &str) -> bool {
        match self {
            Self::Name { finder, .. } => finder.find(name_key.as_bytes()).is_some(),
            Self::Path(term) => entry.path_key.contains(name_key, term),
            Self::Scope(prefixes) => prefixes.iter().any(|prefix| entry.path_key.starts_with(prefix)),
            Self::Folder(name) => entry.path_key.directory_and_name(name_key).0
                .split('/').any(|component| component == name),
            Self::Exclude(term) => term.find(name_key.as_bytes()).is_none(),
            Self::Modified(from, end) => (*from..*end).contains(&entry.modified().max(1)) && entry.modified() != 0,
            Self::Size(range) => !entry.is_directory && entry.modified() != 0 && range.contains(entry.size()),
            Self::Extension(extensions) => !entry.is_directory && has_extension(name_key, extensions),
            Self::Type { extensions, folders } => {
                if entry.is_directory { *folders } else { has_extension(name_key, extensions) }
            }
            Self::Kind { directory } => entry.is_directory == *directory,
        }
    }

    #[cfg(windows)]
    pub(crate) fn matches_previous_name(
        &self,
        old_name: &str,
        entry: &Entry,
    ) -> bool {
        match self {
            Self::Name { finder, .. } => finder.find(old_name.as_bytes()).is_some(),
            _ => self.matches(entry, entry.name_key()),
        }
    }
}

pub(crate) fn has_extension(name: &str, extensions: &[impl AsRef<str>]) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, extension)| {
        !stem.is_empty() && extensions.iter().any(|wanted| wanted.as_ref() == extension)
    })
}
