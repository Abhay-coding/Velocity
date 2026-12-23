/// Kinds of file people ask for by name. The extension lists are sorted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Image,
    Video,
    Audio,
    Document,
    Pdf,
    Spreadsheet,
    Presentation,
    Archive,
    Code,
    Program,
    Folder,
}

impl FileKind {
    pub const ALL: [Self; 11] = [
        Self::Image,
        Self::Video,
        Self::Audio,
        Self::Document,
        Self::Pdf,
        Self::Spreadsheet,
        Self::Presentation,
        Self::Archive,
        Self::Code,
        Self::Program,
        Self::Folder,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Document => "document",
            Self::Pdf => "pdf",
            Self::Spreadsheet => "spreadsheet",
            Self::Presentation => "presentation",
            Self::Archive => "archive",
            Self::Code => "code",
            Self::Program => "program",
            Self::Folder => "folder",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "Images",
            Self::Video => "Videos",
            Self::Audio => "Audio",
            Self::Document => "Documents",
            Self::Pdf => "PDFs",
            Self::Spreadsheet => "Spreadsheets",
            Self::Presentation => "Presentations",
            Self::Archive => "Archives",
            Self::Code => "Code",
            Self::Program => "Programs",
            Self::Folder => "Folders",
        }
    }

    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Image => &[
                "avif", "bmp", "cr2", "dng", "gif", "heic", "heif", "ico", "jfif", "jpeg", "jpg",
                "nef", "png", "psd", "raw", "svg", "tif", "tiff", "webp",
            ],
            Self::Video => &[
                "3gp", "avi", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "webm",
                "wmv",
            ],
            Self::Audio => &[
                "aac", "aiff", "flac", "m4a", "mid", "midi", "mp3", "ogg", "opus", "wav", "wma",
            ],
            Self::Document => &[
                "doc", "docm", "docx", "epub", "md", "odt", "pages", "pdf", "rtf", "tex", "txt",
            ],
            Self::Pdf => &["pdf"],
            Self::Spreadsheet => &["csv", "numbers", "ods", "tsv", "xls", "xlsb", "xlsm", "xlsx"],
            Self::Presentation => &["key", "odp", "pps", "ppsx", "ppt", "pptm", "pptx"],
            Self::Archive => &[
                "7z", "bz2", "cab", "gz", "iso", "rar", "tar", "tgz", "xz", "zip", "zst",
            ],
            Self::Code => &[
                "bat", "c", "cpp", "cs", "css", "go", "h", "hpp", "html", "ipynb", "java", "js",
                "json", "jsx", "kt", "lua", "php", "ps1", "py", "rb", "rs", "scss", "sh", "slint",
                "sql", "swift", "toml", "ts", "tsx", "vue", "xml", "yaml", "yml",
            ],
            Self::Program => &["appx", "bat", "cmd", "exe", "lnk", "msi", "msix"],
            Self::Folder => &[],
        }
    }

    /// Reads one word, singular or plural.
    pub fn parse(word: &str) -> Option<Self> {
        Some(match word.to_ascii_lowercase().as_str() {
            "image" | "images" | "photo" | "photos" | "picture" | "pictures" | "pic" | "pics" => {
                Self::Image
            }
            "video" | "videos" | "movie" | "movies" | "clip" | "clips" => Self::Video,
            "audio" | "music" | "song" | "songs" | "sound" | "sounds" => Self::Audio,
            "document" | "documents" | "doc" | "docs" => Self::Document,
            "pdf" | "pdfs" => Self::Pdf,
            "spreadsheet" | "spreadsheets" | "sheet" | "sheets" => Self::Spreadsheet,
            "presentation" | "presentations" | "slides" | "powerpoint" | "powerpoints" => {
                Self::Presentation
            }
            "archive" | "archives" | "zips" => Self::Archive,
            "code" | "source" => Self::Code,
            "program" | "programs" | "app" | "apps" | "installer" | "installers" => Self::Program,
            "folder" | "folders" | "directory" | "directories" => Self::Folder,
            _ => return None,
        })
    }

    pub fn parse_list(text: &str) -> Option<Vec<Self>> {
        text.split([';', ',']).map(|word| Self::parse(word.trim())).collect()
    }
}

#[cfg(test)]
#[test]
fn extension_lists_are_sorted_and_names_round_trip() {
    for kind in FileKind::ALL {
        assert!(kind.extensions().is_sorted(), "{}", kind.name());
        assert_eq!(FileKind::parse(kind.name()), Some(kind));
        assert_eq!(FileKind::parse(kind.label()), Some(kind));
    }
}
