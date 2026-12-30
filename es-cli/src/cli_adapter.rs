use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use tokio::process::Command;
use tracing::info;

use velocity_core::{
    error::{VelocityError, VelocityResult},
    index_provider::{
        IndexProvider, IndexStats, ProviderCapabilities, SearchKind, SearchQuery, SearchResult,
        SearchResults,
    },
};

pub struct EverythingCliAdapter {
    es_path: PathBuf,
    max_results: usize,
    timeout: Duration,
}

fn kind_switch(kind: SearchKind) -> Option<&'static str> {
    match kind {
        SearchKind::All => None,
        SearchKind::Files => Some("/a-d"),
        SearchKind::Folders => Some("/ad"),
    }
}

impl EverythingCliAdapter {
    pub fn new(es_path: Option<PathBuf>) -> Self {
        let path = es_path.unwrap_or_else(|| {
            let alongside = std::env::current_exe()
                .unwrap_or_default()
                .with_file_name("es.exe");
            let path = std::env::var_os("PATH").unwrap_or_default();
            std::iter::once(alongside.clone())
                .chain(std::env::split_paths(&path).map(|directory| directory.join("es.exe")))
                .chain(
                    ["ProgramFiles", "ProgramFiles(x86)"]
                        .into_iter()
                        .filter_map(std::env::var_os)
                        .map(|directory| PathBuf::from(directory).join("Everything/es.exe")),
                )
                .find(|candidate| candidate.is_file())
                .unwrap_or(alongside)
        });
        let path = std::path::absolute(&path).unwrap_or(path);
        Self {
            es_path: path,
            max_results: 100,
            timeout: Duration::from_secs(10),
        }
    }

    pub fn client_path(&self) -> &std::path::Path {
        &self.es_path
    }

    fn classify_output(&self, output: &Output) -> VelocityResult<()> {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let usage = [stdout.as_ref(), stderr.as_ref()].iter().any(|text| {
            text.lines().take(8).any(|line| {
                let line = line.trim().to_ascii_lowercase();
                line.starts_with("usage:") || line.starts_with("es.exe [")
            })
        });
        let diagnosis = match output.status.code() {
            _ if usage => "Unsupported Everything command syntax. Update the ES client.",
            Some(4 | 6) => "Unsupported Everything command syntax. Update the ES client.",
            Some(7 | 8) => {
                "Everything IPC unavailable. Start the Everything desktop app and retry."
            }
            _ if output.status.success() => return Ok(()),
            _ => "The Everything command failed.",
        };
        Err(VelocityError::IndexProvider(format!(
            "{diagnosis}\nClient {} · {}",
            self.es_path.display(),
            output.status
        )))
    }

    async fn run(
        &self,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    ) -> VelocityResult<Output> {
        let mut command = Command::new(&self.es_path);
        #[cfg(windows)]
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        command
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let output = tokio::time::timeout(self.timeout, command.output())
            .await
            .map_err(|_| {
                VelocityError::IndexProvider(format!(
                    "Everything did not respond in time. Client {}",
                    self.es_path.display()
                ))
            })?
            .map_err(|err| {
                VelocityError::EverythingNotFound(format!(
                    "Could not start {}. {err}",
                    self.es_path.display()
                ))
            })?;
        self.classify_output(&output)?;
        Ok(output)
    }

    pub fn with_max_results(mut self, max: usize) -> Self {
        self.max_results = max;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn build_search_args(&self, query: &SearchQuery) -> Vec<String> {
        let mut args = vec![
            "-utf8".to_string(),
            "-n".to_string(),
            query.offset.saturating_add(query.max_results).to_string(),
            if query.rank == velocity_core::index_provider::Ranking::Newest { "/o-d" } else { "-s" }.to_string(),
        ];
        if query.offset > 0 {
            args.extend(["-viewport-offset".to_string(), query.offset.to_string()]);
        }
        args.extend(kind_switch(query.kind).map(str::to_owned));
        // Prevent search text beginning with '-' from being interpreted as a CLI switch.
        args.extend(["--".to_string(), query.text.clone()]);
        args
    }

    async fn count(&self, text: &str, kind: SearchKind) -> VelocityResult<usize> {
        let args = ["-get-result-count", "-no-digit-grouping"]
            .into_iter()
            .chain(kind_switch(kind))
            .chain(["--", text]);
        let output = self.run(args).await?;
        let output = std::str::from_utf8(&output.stdout).map_err(|e| {
            VelocityError::IndexProvider(format!("Invalid Everything count encoding: {}", e))
        })?;
        output
            .trim()
            .parse()
            .map_err(|e| VelocityError::IndexProvider(format!("Invalid Everything count: {}", e)))
    }

    async fn parse_output(
        &self,
        output: &str,
        kind: SearchKind,
    ) -> VelocityResult<Vec<SearchResult>> {
        let mut results = Vec::new();
        for line in output.lines() {
            if line.is_empty() {
                continue;
            }
            let path = PathBuf::from(line);
            if !path.is_absolute() {
                return Err(VelocityError::IndexProvider(format!(
                    "Everything returned invalid search output. Client {}",
                    self.es_path.display()
                )));
            }
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(line)
                .to_string();

            // Use tokio::fs::metadata for non-blocking I/O
            let metadata = tokio::fs::metadata(&path).await.ok();
            let is_directory = kind
                .directory()
                .unwrap_or_else(|| metadata.as_ref().is_some_and(|m| m.is_dir()));
            let size = metadata.as_ref().map(|m| m.len());
            let modified = metadata
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs());

            let extension = path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_lowercase());

            results.push(SearchResult {
                name,
                previous_name: None,
                event: None,
                suggested_name: Vec::new(),
                path,
                size,
                modified,
                extension,
                is_directory,
                archive: None,
            });
        }
        Ok(results)
    }
}

#[async_trait::async_trait]
impl IndexProvider for EverythingCliAdapter {
    async fn initialize(&self) -> VelocityResult<()> {
        let probe = SearchQuery {
            scope: None,
            text: String::new(),
            max_results: 1,
            offset: 0,
            roots: Vec::new(),
            rank: Default::default(),
            only: None,
            close: 0,
            inside: false,
            kind: SearchKind::All,
        };
        let output = self.run(self.build_search_args(&probe)).await?;
        let text = std::str::from_utf8(&output.stdout).map_err(|err| {
            VelocityError::IndexProvider(format!(
                "Invalid ES output from {}. {err}",
                self.es_path.display()
            ))
        })?;
        self.parse_output(text.trim_start_matches('\u{feff}'), SearchKind::All)
            .await?;
        info!(client = %self.es_path.display(), "Everything CLI adapter initialized");
        Ok(())
    }

    async fn search(&self, query: SearchQuery) -> VelocityResult<SearchResults> {
        if query.scope.is_some() {
            return Err(VelocityError::InvalidQuery("Project scope requires native search".into()));
        }
        velocity_core::index_provider::EventQuery::reject_if_unsupported(&query.text)?;
        let start = Instant::now();
        let count_only = query.max_results == 0;
        let mut search = query.clone();
        if count_only {
            search.max_results = 1;
        }
        let output = self.run(self.build_search_args(&search)).await?;
        let text = std::str::from_utf8(&output.stdout).map_err(|err| {
            VelocityError::IndexProvider(format!(
                "Invalid ES output from {}. {err}",
                self.es_path.display()
            ))
        })?;
        let results = tokio::time::timeout(
            self.timeout.saturating_sub(start.elapsed()),
            self.parse_output(text.trim_start_matches('\u{feff}'), query.kind),
        )
        .await
        .map_err(|_| {
            VelocityError::IndexProvider(format!(
                "Search metadata timed out. Client {}",
                self.es_path.display()
            ))
        })??;
        let results_count = if count_only { 0 } else { results.len() };
        // A successful query is usable even when the optional count command fails.
        let count_budget = self
            .timeout
            .saturating_sub(start.elapsed())
            .min(Duration::from_millis(500));
        let total_count = tokio::time::timeout(count_budget, self.count(&query.text, query.kind))
            .await
            .ok()
            .and_then(Result::ok);

        let query_time_ms = start.elapsed().as_millis() as u64;
        info!(client = %self.es_path.display(), results_count, query_time_ms, "Everything search completed");

        Ok(SearchResults {
            results: if count_only { Vec::new() } else { results },
            snapshot_revision: None,
            total_count,
            query_time_ms,
            partial: total_count
                .is_none_or(|count| query.offset.saturating_add(results_count) < count),
            observed: Vec::new(),
        })
    }
    async fn stats(&self) -> VelocityResult<IndexStats> {
        let total_files = self.count("", SearchKind::All).await? as u64;

        Ok(IndexStats {
            total_files,
            total_size: 0, // Not available from es.exe easily
            index_size_bytes: None,
            last_updated: None,
            drives_indexed: vec![],
            is_indexing: false,
            indexing_progress: None,
        })
    }

    async fn reindex(&self) -> VelocityResult<()> {
        Err(VelocityError::NotImplemented(
            "Reindexing through the Everything adapter".into(),
        ))
    }

    async fn pause_indexing(&self) -> VelocityResult<()> {
        Err(VelocityError::NotImplemented(
            "Pausing Everything indexing".into(),
        ))
    }

    async fn resume_indexing(&self) -> VelocityResult<()> {
        Err(VelocityError::NotImplemented(
            "Resuming Everything indexing".into(),
        ))
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            name: "Everything CLI".to_string(),
            supports_realtime: true,
            supports_operators: true,
            supports_content_search: false,
            supports_preview: false,
            requires_admin: false,
            version: "1.0".to_string(),
        }
    }

    async fn shutdown(&self) -> VelocityResult<()> {
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn diagnoses_controlled_clients_and_keeps_successful_uncounted_results() {
        let directory =
            std::env::temp_dir().join(format!("velocity-es-diagnostics-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(directory.clone());
        let source = directory.join("controlled_es.rs");
        let client = directory.join("es.exe");
        std::fs::write(&source, r#"
fn main() {
    let executable = std::env::current_exe().unwrap();
    match executable.file_stem().unwrap().to_str().unwrap() {
        "usage" => { println!("Usage: es.exe [options] search text"); std::process::exit(1); }
        "ipc" => { std::process::exit(8); }
        "uncounted" if std::env::args().any(|arg| arg == "-get-result-count") => std::process::exit(6),
        "uncounted" => println!(r"C:\Synthetic\report.txt"),
        "empty" if std::env::args().any(|arg| arg == "-get-result-count") => println!("0"),
        _ => {}
    }
}
"#).unwrap();
        let compiled = std::process::Command::new("rustc")
            .arg(&source)
            .arg("-o")
            .arg(&client)
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let adapter = |name: &str| {
            let executable = directory.join(format!("{name}.exe"));
            std::fs::copy(&client, &executable).unwrap();
            let adapter = EverythingCliAdapter::new(Some(executable.clone()));
            assert_eq!(adapter.client_path(), executable);
            adapter
        };
        let query = SearchQuery {
            scope: None,
            text: "report".into(),
            max_results: 10,
            offset: 0,
            roots: Vec::new(),
            rank: Default::default(),
            only: None,
            close: 0,
            inside: false,
            kind: SearchKind::All,
        };
        for (name, diagnosis) in [
            ("usage", "Unsupported Everything command syntax"),
            ("ipc", "Everything IPC unavailable"),
        ] {
            let provider = adapter(name);
            let error = provider.initialize().await.unwrap_err().to_string();
            assert!(
                error.contains(diagnosis)
                    && error.contains(&*provider.client_path().to_string_lossy())
            );
            assert!(provider.search(query.clone()).await.is_err());
        }
        let provider = adapter("uncounted");
        provider.initialize().await.unwrap();
        let uncounted = provider.search(query.clone()).await.unwrap();
        assert_eq!(uncounted.results[0].name, "report.txt");
        assert_eq!(uncounted.total_count, None);
        let empty = adapter("empty").search(query).await.unwrap();
        assert!(empty.results.is_empty());
        assert_eq!(empty.total_count, Some(0));
    }

    #[test]
    fn normal_query_follows_options_and_switch_terminator() {
        let adapter = EverythingCliAdapter::new(None);
        let query = SearchQuery {
            scope: None,
            text: "report 2026".into(),
            max_results: 10,
            offset: 0,
            roots: Vec::new(),
            rank: Default::default(),
            only: None,
            close: 0,
            inside: false,
            kind: SearchKind::All,
        };
        assert_eq!(
            adapter.build_search_args(&query),
            ["-utf8", "-n", "10", "-s", "--", "report 2026"]
        );
    }

    #[test]
    fn slash_prefixed_query_remains_one_search_argument() {
        let adapter = EverythingCliAdapter::new(None);
        let query = SearchQuery {
            scope: None,
            text: "/?".into(),
            max_results: 10,
            offset: 0,
            roots: Vec::new(),
            rank: Default::default(),
            only: None,
            close: 0,
            inside: false,
            kind: SearchKind::All,
        };
        assert_eq!(
            adapter.build_search_args(&query),
            ["-utf8", "-n", "10", "-s", "--", "/?"]
        );
    }

    #[test]
    fn search_query_cannot_become_an_es_command_line_switch() {
        let adapter = EverythingCliAdapter::new(None);
        let query = SearchQuery {
            scope: None,
            text: "-exit".into(),
            max_results: 25,
            offset: 10,
            roots: Vec::new(),
            rank: Default::default(),
            only: None,
            close: 0,
            inside: false,
            kind: SearchKind::All,
        };
        assert_eq!(
            adapter.build_search_args(&query),
            [
                "-utf8",
                "-n",
                "35",
                "-s",
                "-viewport-offset",
                "10",
                "--",
                "-exit"
            ]
        );
    }
}
