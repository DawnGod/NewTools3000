use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use fuzzy_matcher::{FuzzyMatcher, skim::SkimMatcherV2};
use ignore::{DirEntry, WalkBuilder};

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub roots: Vec<PathBuf>,
    pub max_results: usize,
    pub max_depth: Option<usize>,
}

impl SearchOptions {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots, max_results: 100, max_depth: Some(12) }
    }

    pub fn user_locations() -> Self {
        let roots = dirs::UserDirs::new()
            .map(|user| vec![user.home_dir().to_path_buf()])
            .unwrap_or_else(|| std::env::current_dir().into_iter().collect());
        Self::new(roots)
    }
}

#[derive(Debug, Clone)]
pub struct SearchResult {
    pub path: PathBuf,
    pub name: String,
    pub is_directory: bool,
    pub score: i64,
}

#[derive(Debug, Clone, Default)]
pub struct SearchSummary {
    pub results: Vec<SearchResult>,
    pub scanned_entries: usize,
    pub skipped_errors: usize,
    pub truncated: bool,
}

pub fn search_files(
    query: &str,
    options: &SearchOptions,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<SearchSummary> {
    let query = query.trim();
    if query.is_empty() {
        bail!("Search query cannot be empty");
    }
    if options.max_results == 0 {
        return Ok(SearchSummary::default());
    }

    let matcher = SkimMatcherV2::default().smart_case();
    let mut summary = SearchSummary::default();
    let mut candidates = Vec::new();

    for root in &options.roots {
        if is_cancelled() {
            break;
        }
        if !root.exists() {
            continue;
        }

        let walker = WalkBuilder::new(root)
            .hidden(true)
            .git_ignore(true)
            .parents(true)
            .follow_links(false)
            .max_depth(options.max_depth)
            .build();

        for entry in walker {
            if is_cancelled() {
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    summary.skipped_errors += 1;
                    continue;
                }
            };
            summary.scanned_entries += 1;
            if let Some(result) = score_entry(&matcher, &entry, query) {
                candidates.push(result);
            }
        }
    }

    candidates.sort_unstable_by(|left, right| {
        right.score.cmp(&left.score).then_with(|| left.name.cmp(&right.name))
    });
    summary.truncated = candidates.len() > options.max_results;
    candidates.truncate(options.max_results);
    summary.results = candidates;
    Ok(summary)
}

fn score_entry(matcher: &SkimMatcherV2, entry: &DirEntry, query: &str) -> Option<SearchResult> {
    let path = entry.path();
    let name = entry.file_name().to_string_lossy().into_owned();
    let path_text = path.to_string_lossy();
    let score = matcher.fuzzy_match(&name, query)
        .or_else(|| matcher.fuzzy_match(&path_text, query))?;
    let is_directory = entry.file_type().is_some_and(|kind| kind.is_dir());

    Some(SearchResult {
        path: path.to_path_buf(),
        name,
        is_directory,
        score,
    })
}

pub fn default_open_target(path: &Path) -> &Path {
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn fuzzy_search_finds_files_and_directories() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("Projects")).unwrap();
        fs::write(directory.path().join("Projects").join("NewTools3000.txt"), "test").unwrap();
        fs::write(directory.path().join("notes.md"), "test").unwrap();

        let options = SearchOptions::new(vec![directory.path().to_path_buf()]);
        let summary = search_files("nt3", &options, || false).unwrap();

        assert!(summary.results.iter().any(|item| item.name == "NewTools3000.txt"));
    }

    #[test]
    fn empty_query_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let options = SearchOptions::new(vec![directory.path().to_path_buf()]);
        assert!(search_files("  ", &options, || false).is_err());
    }

    #[test]
    fn cancellation_stops_traversal() {
        let directory = tempfile::tempdir().unwrap();
        for index in 0..20 {
            fs::write(directory.path().join(format!("item-{index}.txt")), "test").unwrap();
        }
        let options = SearchOptions::new(vec![directory.path().to_path_buf()]);
        let summary = search_files("item", &options, || true).unwrap();
        assert_eq!(summary.scanned_entries, 0);
    }
}
