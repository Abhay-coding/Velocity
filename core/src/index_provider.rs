use crate::VelocityResult;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<PathBuf>,
    pub text: String,
    pub max_results: usize,
    pub offset: usize,
    #[serde(default)]
    pub kind: SearchKind,
    /// Folders or drives to search. Empty means everything in the index.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roots: Vec<PathBuf>,
    #[serde(default)]
    pub rank: Ranking,
    /// Only return these files, for example the ones that contain a phrase.
    #[serde(skip)]
    pub only: Option<Arc<Vec<PathBuf>>>,
    /// This many files at the end of `only` are ordered by how close they are to the
    /// request. They follow the others, unless results are ordered by name or size.
    #[serde(skip)]
    pub close: usize,
    /// Also find the files inside archives that were indexed for this.
    #[serde(skip)]
    pub inside: bool,
}

impl SearchQuery {
    pub fn new(text: impl Into<String>, max_results: usize) -> Self {
        Self {
            scope: None,
            text: text.into(),
            max_results,
            offset: 0,
            kind: SearchKind::All,
            roots: Vec::new(),
            rank: Ranking::Name,
            only: None,
            close: 0,
            inside: false,
        }
    }
}

/// The order of results. Equal results always fall back to name, then path.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ranking {
    #[default]
    Name,
    Newest,
    Relevance,
    Size,
}

impl Ranking {
    pub const ALL: [Self; 4] = [Self::Newest, Self::Relevance, Self::Name, Self::Size];

    pub fn name(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Newest => "newest",
            Self::Relevance => "relevance",
            Self::Size => "size",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Name A to Z",
            Self::Newest => "Newest first",
            Self::Relevance => "Best match first",
            Self::Size => "Largest first",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.to_ascii_lowercase().as_str() {
            "name" => Self::Name,
            "newest" | "date" | "modified" => Self::Newest,
            "relevance" | "best" => Self::Relevance,
            "size" | "largest" => Self::Size,
            _ => return None,
        })
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchKind {
    #[default]
    All,
    Files,
    Folders,
}

impl SearchKind {
    pub fn directory(self) -> Option<bool> {
        match self {
            Self::All => None,
            Self::Files => Some(false),
            Self::Folders => Some(true),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<FileEvent>,
    /// Highlighted filename for a suggestion shown when there were no exact matches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_name: Vec<NameSpan>,
    pub path: PathBuf,
    pub size: Option<u64>,
    pub modified: Option<u64>, // Unix timestamp
    pub extension: Option<String>,
    pub is_directory: bool,
    /// The archive that holds this file. `path` then goes on behind the archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NameSpan {
    pub text: String,
    pub matched: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResults {
    pub results: Vec<SearchResult>,
    /// Revision of the snapshot used for this page, when the provider can identify it.
    #[serde(default)]
    pub snapshot_revision: Option<u64>,
    /// Exact matching count when available. Suggestions are excluded.
    pub total_count: Option<usize>,
    pub query_time_ms: u64,
    pub partial: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observed: Vec<Observation>,
}

/// A progressive search either returns a complete response or finishes the
/// exact count for the preliminary page it already delivered.
pub enum SearchCompletion {
    Page(SearchResults),
    Count { revision: u64, total: usize },
}

pub type SearchPageCallback = Box<dyn FnOnce(SearchResults) + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileEventKind {
    Appeared,
    Renamed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEvent {
    pub kind: FileEventKind,
    pub at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    pub root: PathBuf,
    pub from: u64,
    pub through: u64,
}

pub enum EventQuery {
    AppearedToday(String),
    RenamedThisSession,
}

impl EventQuery {
    pub fn parse(text: &str) -> VelocityResult<Option<Self>> {
        let text = text.trim();
        if text.eq_ignore_ascii_case("renamed this session") {
            return Ok(Some(Self::RenamedThisSession));
        }
        let prefix = "appeared in ";
        if !text.get(..prefix.len()).is_some_and(|start| start.eq_ignore_ascii_case(prefix)) {
            return Ok(None);
        }
        let text = text.to_lowercase();
        let folder = &text[prefix.len()..];
        let folder = folder.strip_suffix(" today").map(str::trim).unwrap_or_default();
        let folder = folder.strip_prefix('"').and_then(|name| name.strip_suffix('"')).unwrap_or(folder);
        if folder.is_empty() || folder.contains(['/', '\\', '"', ':']) {
            return Err(crate::VelocityError::InvalidQuery(
                "Use appeared in <folder name> today, or renamed this session.".into(),
            ));
        }
        Ok(Some(Self::AppearedToday(folder.to_owned())))
    }

    pub fn reject_if_unsupported(text: &str) -> VelocityResult<()> {
        if Self::parse(text)?.is_some() {
            return Err(crate::VelocityError::InvalidQuery(
                "Event search requires an active NTFS journal on a whole local drive.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexStats {
    pub total_files: u64,
    pub total_size: u64,
    /// None when the provider does not measure it.
    pub index_size_bytes: Option<u64>,
    /// When the index was last completed, in seconds since 1970.
    pub last_updated: Option<u64>,
    pub drives_indexed: Vec<String>,
    pub is_indexing: bool,
    pub indexing_progress: Option<IndexingProgress>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexingProgress {
    pub current_drive: String,
    pub files_processed: u64,
    /// None when the total is not known yet.
    pub estimated_total: Option<u64>,
    pub current_path: Option<String>,
}

#[async_trait::async_trait]
pub trait IndexProvider: Send + Sync {
    /// Initialize the provider (connect to Everything, open MFT, etc.)
    async fn initialize(&self) -> VelocityResult<()>;

    /// Search for files matching the query
    async fn search(&self, query: SearchQuery) -> VelocityResult<SearchResults>;
    /// Optionally deliver a page whose order and revision are already final,
    /// then return its exact count. Providers may return a complete page instead.
    async fn search_progressive(
        &self,
        query: SearchQuery,
        _first_page: SearchPageCallback,
    ) -> VelocityResult<SearchCompletion> {
        self.search(query).await.map(SearchCompletion::Page)
    }

    /// Get index statistics
    async fn stats(&self) -> VelocityResult<IndexStats>;

    /// Start or trigger a full re-index
    async fn reindex(&self) -> VelocityResult<()>;

    /// Pause indexing
    async fn pause_indexing(&self) -> VelocityResult<()>;

    /// Resume indexing
    async fn resume_indexing(&self) -> VelocityResult<()>;

    /// Get provider capabilities
    fn capabilities(&self) -> ProviderCapabilities;

    /// Shutdown the provider
    async fn shutdown(&self) -> VelocityResult<()>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    pub name: String,
    pub supports_realtime: bool,
    pub supports_operators: bool,
    pub supports_content_search: bool,
    pub supports_preview: bool,
    pub requires_admin: bool,
    pub version: String,
}

// Re-export async_trait for consumers
pub use async_trait::async_trait;
