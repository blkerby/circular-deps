use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use csv::{ReaderBuilder, StringRecord};
use flate2::read::GzDecoder;
use semver::Version;
use tar::Archive;
use url::Url;

#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub dump_path: PathBuf,
    pub witness_limit: usize,
}

#[derive(Debug, Clone, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct RepoId(String);

impl RepoId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone)]
struct CrateInfo {
    name: String,
    repo: Option<RepoId>,
    downloads: u64,
}

#[derive(Debug, Clone)]
struct VersionInfo {
    crate_id: u64,
    num: String,
    published_at: Option<DateTime<Utc>>,
    semver: Option<Version>,
}

#[derive(Debug, Clone)]
pub struct Witness {
    pub from_crate: String,
    pub from_version: String,
    pub to_crate: String,
}

#[derive(Debug, Clone)]
pub struct ReciprocalPair {
    pub repo_a: RepoId,
    pub repo_b: RepoId,
    pub repo_a_downloads: u64,
    pub repo_b_downloads: u64,
    pub a_to_b: Vec<Witness>,
    pub b_to_a: Vec<Witness>,
}

#[derive(Debug, Default)]
struct DumpTables {
    crates: Vec<u8>,
    crate_downloads: Vec<u8>,
    versions: Vec<u8>,
    dependencies: Vec<u8>,
}

#[derive(Debug, Default)]
struct ScanData {
    crates: HashMap<u64, CrateInfo>,
    crate_names: HashMap<String, u64>,
    versions_by_id: HashMap<u64, VersionInfo>,
    selected_versions: HashMap<u64, u64>,
}

pub fn scan_dump(options: &ScanOptions) -> Result<Vec<ReciprocalPair>> {
    let tables = read_dump_tables(&options.dump_path)?;
    let mut data = ScanData::default();

    load_crates(&tables.crates, &mut data)?;
    load_crate_downloads(&tables.crate_downloads, &mut data)?;
    load_versions(&tables.versions, &mut data)?;
    let repo_edges = load_repo_edges(&tables.dependencies, &data)?;
    let repo_downloads = repo_downloads(&data);

    Ok(find_reciprocal_pairs(repo_edges, &repo_downloads))
}

pub fn format_text(pairs: &[ReciprocalPair], witness_limit: usize) -> String {
    if pairs.is_empty() {
        return "No reciprocal repository dependency pairs found.\n".to_string();
    }

    let mut out = String::new();
    for pair in pairs {
        out.push_str(pair.repo_a.as_str());
        out.push_str(" <-> ");
        out.push_str(pair.repo_b.as_str());
        out.push_str(" (");
        out.push_str(&format_downloads(
            pair.repo_a_downloads + pair.repo_b_downloads,
        ));
        out.push_str(" downloads)");
        out.push('\n');
        out.push_str("  ->\n");
        write_forward_witnesses(&mut out, &pair.a_to_b, witness_limit);
        out.push_str("  <-\n");
        write_reverse_witnesses(&mut out, &pair.b_to_a, witness_limit);
        out.push('\n');
    }
    out
}

fn write_forward_witnesses(out: &mut String, witnesses: &[Witness], limit: usize) {
    let shown = witnesses.len().min(limit);
    for witness in &witnesses[..shown] {
        out.push_str("    ");
        out.push_str(&witness.from_crate);
        out.push(' ');
        out.push_str(&witness.from_version);
        out.push_str(" -> ");
        out.push_str(&witness.to_crate);
        out.push('\n');
    }
    if witnesses.len() > shown {
        out.push_str("    ... ");
        out.push_str(&(witnesses.len() - shown).to_string());
        out.push_str(" more -> edges\n");
    }
}

fn write_reverse_witnesses(out: &mut String, witnesses: &[Witness], limit: usize) {
    let shown = witnesses.len().min(limit);
    for witness in &witnesses[..shown] {
        out.push_str("    ");
        out.push_str(&witness.to_crate);
        out.push_str(" <- ");
        out.push_str(&witness.from_crate);
        out.push(' ');
        out.push_str(&witness.from_version);
        out.push('\n');
    }
    if witnesses.len() > shown {
        out.push_str("    ... ");
        out.push_str(&(witnesses.len() - shown).to_string());
        out.push_str(" more <- edges\n");
    }
}

fn read_dump_tables(path: &Path) -> Result<DumpTables> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);
    let mut tables = DumpTables::default();

    for entry in archive.entries().context("reading dump tar entries")? {
        let mut entry = entry.context("reading dump tar entry")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }

        let path = entry.path().context("reading dump entry path")?;
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };

        match file_name {
            "crates.csv" => {
                entry
                    .read_to_end(&mut tables.crates)
                    .context("reading crates.csv")?;
            }
            "crate_downloads.csv" => {
                entry
                    .read_to_end(&mut tables.crate_downloads)
                    .context("reading crate_downloads.csv")?;
            }
            "versions.csv" => {
                entry
                    .read_to_end(&mut tables.versions)
                    .context("reading versions.csv")?;
            }
            "dependencies.csv" => {
                entry
                    .read_to_end(&mut tables.dependencies)
                    .context("reading dependencies.csv")?;
            }
            _ => {}
        };
    }

    if tables.crates.is_empty() {
        bail!("db dump did not contain crates.csv");
    }
    if tables.crate_downloads.is_empty() {
        bail!("db dump did not contain crate_downloads.csv");
    }
    if tables.versions.is_empty() {
        bail!("db dump did not contain versions.csv");
    }
    if tables.dependencies.is_empty() {
        bail!("db dump did not contain dependencies.csv");
    }

    Ok(tables)
}

fn load_crates(bytes: &[u8], data: &mut ScanData) -> Result<()> {
    let mut reader = ReaderBuilder::new().from_reader(Cursor::new(bytes));
    let headers = Headers::new(reader.headers().context("reading crates.csv headers")?);
    let id_col = headers.required(&["id"], "crates.csv")?;
    let name_col = headers.required(&["name"], "crates.csv")?;
    let repo_col = headers.optional(&["repository", "repository_url", "repo"]);

    for record in reader.records() {
        let record = record.context("reading crates.csv record")?;
        let id = parse_u64(field(&record, id_col), "crates.id")?;
        let name = field(&record, name_col).to_string();
        let repo = repo_col.and_then(|col| normalize_repo(field(&record, col)));

        data.crate_names.insert(name.clone(), id);
        data.crates.insert(
            id,
            CrateInfo {
                name,
                repo,
                downloads: 0,
            },
        );
    }

    Ok(())
}

fn load_crate_downloads(bytes: &[u8], data: &mut ScanData) -> Result<()> {
    let mut reader = ReaderBuilder::new().from_reader(Cursor::new(bytes));
    let headers = Headers::new(
        reader
            .headers()
            .context("reading crate_downloads.csv headers")?,
    );
    let crate_id_col = headers.required(&["crate_id"], "crate_downloads.csv")?;
    let downloads_col = headers.required(&["downloads"], "crate_downloads.csv")?;

    for record in reader.records() {
        let record = record.context("reading crate_downloads.csv record")?;
        let crate_id = parse_u64(field(&record, crate_id_col), "crate_downloads.crate_id")?;
        let downloads = parse_u64(field(&record, downloads_col), "crate_downloads.downloads")?;
        if let Some(crate_info) = data.crates.get_mut(&crate_id) {
            crate_info.downloads = downloads;
        }
    }

    Ok(())
}

fn load_versions(bytes: &[u8], data: &mut ScanData) -> Result<()> {
    let mut reader = ReaderBuilder::new().from_reader(Cursor::new(bytes));
    let headers = Headers::new(reader.headers().context("reading versions.csv headers")?);
    let id_col = headers.required(&["id"], "versions.csv")?;
    let crate_id_col = headers.required(&["crate_id"], "versions.csv")?;
    let num_col = headers.required(&["num", "version"], "versions.csv")?;
    let yanked_col = headers.optional(&["yanked"]);
    let time_col = headers.optional(&["published_at", "created_at", "updated_at"]);

    let mut selected: HashMap<u64, u64> = HashMap::new();

    for record in reader.records() {
        let record = record.context("reading versions.csv record")?;
        let id = parse_u64(field(&record, id_col), "versions.id")?;
        let crate_id = parse_u64(field(&record, crate_id_col), "versions.crate_id")?;
        let num = field(&record, num_col).to_string();
        let yanked = yanked_col
            .map(|col| parse_boolish(field(&record, col)))
            .unwrap_or(false);
        let published_at = time_col.and_then(|col| parse_datetime(field(&record, col)));
        let semver = Version::parse(num.trim_start_matches('v')).ok();

        let info = VersionInfo {
            crate_id,
            num,
            published_at,
            semver,
        };

        data.versions_by_id.insert(id, info);

        if yanked {
            continue;
        }

        match selected.get(&crate_id).copied() {
            Some(current_id) => {
                let current = data
                    .versions_by_id
                    .get(&current_id)
                    .expect("selected version exists");
                let candidate = data.versions_by_id.get(&id).expect("candidate exists");
                if compare_versions(candidate, id, current, current_id) == Ordering::Greater {
                    selected.insert(crate_id, id);
                }
            }
            None => {
                selected.insert(crate_id, id);
            }
        }
    }

    data.selected_versions = selected;
    Ok(())
}

type RepoEdges = BTreeMap<(RepoId, RepoId), Vec<Witness>>;

fn load_repo_edges(bytes: &[u8], data: &ScanData) -> Result<RepoEdges> {
    let selected_version_ids: BTreeSet<u64> = data.selected_versions.values().copied().collect();
    let mut reader = ReaderBuilder::new().from_reader(Cursor::new(bytes));
    let headers = Headers::new(
        reader
            .headers()
            .context("reading dependencies.csv headers")?,
    );
    let version_id_col = headers.required(&["version_id"], "dependencies.csv")?;
    let target_id_col = headers.optional(&["crate_id"]);
    let target_name_col = headers.optional(&["crate_name", "name", "crate"]);
    let kind_col = headers.optional(&["kind"]);

    if target_id_col.is_none() && target_name_col.is_none() {
        bail!(
            "dependencies.csv must contain one of crate_id, crate_name, name, or crate target columns"
        );
    }

    let mut edges = RepoEdges::new();

    for record in reader.records() {
        let record = record.context("reading dependencies.csv record")?;
        let version_id = parse_u64(field(&record, version_id_col), "dependencies.version_id")?;
        if !selected_version_ids.contains(&version_id) {
            continue;
        }

        if let Some(kind_col) = kind_col
            && !is_normal_dependency(field(&record, kind_col))
        {
            continue;
        }

        let Some(to_crate_id) =
            resolve_dependency_target(&record, target_id_col, target_name_col, data)?
        else {
            continue;
        };

        let Some(from_version) = data.versions_by_id.get(&version_id) else {
            continue;
        };
        let from_crate_id = from_version.crate_id;

        let Some(from_crate) = data.crates.get(&from_crate_id) else {
            continue;
        };
        let Some(to_crate) = data.crates.get(&to_crate_id) else {
            continue;
        };
        let (Some(from_repo), Some(to_repo)) = (&from_crate.repo, &to_crate.repo) else {
            continue;
        };
        if from_repo == to_repo {
            continue;
        }

        edges
            .entry((from_repo.clone(), to_repo.clone()))
            .or_default()
            .push(Witness {
                from_crate: from_crate.name.clone(),
                from_version: from_version.num.clone(),
                to_crate: to_crate.name.clone(),
            });
    }

    for witnesses in edges.values_mut() {
        witnesses.sort_by(|a, b| {
            (&a.from_crate, &a.from_version, &a.to_crate).cmp(&(
                &b.from_crate,
                &b.from_version,
                &b.to_crate,
            ))
        });
        witnesses.dedup_by(|a, b| {
            a.from_crate == b.from_crate
                && a.from_version == b.from_version
                && a.to_crate == b.to_crate
        });
    }

    Ok(edges)
}

fn repo_downloads(data: &ScanData) -> HashMap<RepoId, u64> {
    let mut downloads = HashMap::new();
    for crate_info in data.crates.values() {
        if let Some(repo) = &crate_info.repo {
            *downloads.entry(repo.clone()).or_default() += crate_info.downloads;
        }
    }
    downloads
}

fn find_reciprocal_pairs(
    edges: RepoEdges,
    repo_downloads: &HashMap<RepoId, u64>,
) -> Vec<ReciprocalPair> {
    let mut pairs = Vec::new();

    for ((repo_a, repo_b), a_to_b) in &edges {
        if repo_a >= repo_b {
            continue;
        }
        if let Some(b_to_a) = edges.get(&(repo_b.clone(), repo_a.clone())) {
            pairs.push(ReciprocalPair {
                repo_a: repo_a.clone(),
                repo_b: repo_b.clone(),
                repo_a_downloads: repo_downloads.get(repo_a).copied().unwrap_or(0),
                repo_b_downloads: repo_downloads.get(repo_b).copied().unwrap_or(0),
                a_to_b: a_to_b.clone(),
                b_to_a: b_to_a.clone(),
            });
        }
    }

    pairs.sort_by(|left, right| {
        let left_downloads = left.repo_a_downloads + left.repo_b_downloads;
        let right_downloads = right.repo_a_downloads + right.repo_b_downloads;
        right_downloads
            .cmp(&left_downloads)
            .then_with(|| left.repo_a.cmp(&right.repo_a))
            .then_with(|| left.repo_b.cmp(&right.repo_b))
    });

    pairs
}

fn format_downloads(downloads: u64) -> String {
    let raw = downloads.to_string();
    let mut output = String::with_capacity(raw.len() + raw.len() / 3);
    for (index, ch) in raw.chars().rev().enumerate() {
        if index > 0 && index % 3 == 0 {
            output.push(',');
        }
        output.push(ch);
    }
    output.chars().rev().collect()
}

fn resolve_dependency_target(
    record: &StringRecord,
    target_id_col: Option<usize>,
    target_name_col: Option<usize>,
    data: &ScanData,
) -> Result<Option<u64>> {
    if let Some(col) = target_id_col {
        let value = field(record, col);
        if !value.trim().is_empty() {
            return Ok(Some(parse_u64(value, "dependencies.crate_id")?));
        }
    }

    if let Some(col) = target_name_col {
        let name = field(record, col);
        return Ok(data.crate_names.get(name).copied());
    }

    Ok(None)
}

fn compare_versions(
    candidate: &VersionInfo,
    candidate_id: u64,
    current: &VersionInfo,
    current_id: u64,
) -> Ordering {
    match (candidate.published_at, current.published_at) {
        (Some(left), Some(right)) => left.cmp(&right),
        _ => match (&candidate.semver, &current.semver) {
            (Some(left), Some(right)) => left.cmp(right),
            _ => candidate_id.cmp(&current_id),
        },
    }
}

fn normalize_repo(raw: &str) -> Option<RepoId> {
    let mut value = raw.trim();
    if value.is_empty() {
        return None;
    }

    let ssh_github = "git@github.com:";
    if let Some(rest) = value.strip_prefix(ssh_github) {
        value = rest;
        let path = strip_git_suffix(strip_url_noise(value).trim_matches('/'));
        let (owner, repo) = path.split_once('/')?;
        return Some(RepoId(format!(
            "https://github.com/{}/{}",
            owner.to_ascii_lowercase(),
            repo.to_ascii_lowercase()
        )));
    }

    let normalized = value
        .strip_prefix("git+")
        .unwrap_or(value)
        .trim_end_matches('/');

    let mut url = Url::parse(normalized).ok()?;

    if url.scheme() == "ssh" && url.host_str() == Some("github.com") {
        let segments: Vec<_> = url.path_segments()?.collect();
        if segments.len() >= 2 {
            return Some(RepoId(format!(
                "https://github.com/{}/{}",
                segments[0].to_ascii_lowercase(),
                strip_git_suffix(segments[1]).to_ascii_lowercase()
            )));
        }
    }

    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }

    url.set_fragment(None);
    url.set_query(None);

    let host = url.host_str()?.to_ascii_lowercase();
    let segments: Vec<String> = url
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    if host == "github.com" {
        if segments.len() < 2 {
            return None;
        }
        return Some(RepoId(format!(
            "https://github.com/{}/{}",
            segments[0].to_ascii_lowercase(),
            strip_git_suffix(&segments[1]).to_ascii_lowercase()
        )));
    }

    if segments.is_empty() {
        return None;
    }

    let mut output = format!("{}://{}", url.scheme(), host);
    if let Some(port) = url.port() {
        output.push(':');
        output.push_str(&port.to_string());
    }
    output.push('/');
    let mut cleaned_segments = segments;
    if let Some(last) = cleaned_segments.last_mut() {
        *last = strip_git_suffix(last).to_string();
    }
    output.push_str(&cleaned_segments.join("/"));
    Some(RepoId(output.trim_end_matches('/').to_string()))
}

fn strip_url_noise(value: &str) -> &str {
    value
        .split_once('#')
        .map(|(left, _)| left)
        .unwrap_or(value)
        .split_once('?')
        .map(|(left, _)| left)
        .unwrap_or(value)
}

fn strip_git_suffix(value: &str) -> &str {
    value.strip_suffix(".git").unwrap_or(value)
}

fn is_normal_dependency(kind: &str) -> bool {
    let normalized = kind.trim().to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "" | "normal" | "runtime" | "regular" | "0"
    )
}

fn parse_boolish(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "t" | "true" | "1" | "yes" | "y"
    )
}

fn parse_datetime(value: &str) -> Option<DateTime<Utc>> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }

    DateTime::parse_from_rfc3339(value)
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|_| {
            DateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f%#z")
                .map(|dt| dt.with_timezone(&Utc))
        })
        .or_else(|_| {
            DateTime::parse_from_str(&format!("{value}+0000"), "%Y-%m-%d %H:%M:%S%.f%#z")
                .map(|dt| dt.with_timezone(&Utc))
        })
        .ok()
}

fn parse_u64(value: &str, name: &str) -> Result<u64> {
    value
        .trim()
        .parse::<u64>()
        .with_context(|| format!("parsing {name} from {value:?}"))
}

fn field(record: &StringRecord, col: usize) -> &str {
    record.get(col).unwrap_or("")
}

struct Headers {
    positions: HashMap<String, usize>,
}

impl Headers {
    fn new(record: &StringRecord) -> Self {
        let positions = record
            .iter()
            .enumerate()
            .map(|(index, name)| (name.to_ascii_lowercase(), index))
            .collect();
        Self { positions }
    }

    fn required(&self, names: &[&str], file: &str) -> Result<usize> {
        self.optional(names).ok_or_else(|| {
            anyhow!(
                "{file} is missing required column; expected one of: {}",
                names.join(", ")
            )
        })
    }

    fn optional(&self, names: &[&str]) -> Option<usize> {
        names
            .iter()
            .find_map(|name| self.positions.get(&name.to_ascii_lowercase()).copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use tar::{Builder, Header};
    use tempfile::tempdir;

    #[test]
    fn normalizes_common_github_forms() {
        assert_eq!(
            normalize_repo("git+https://github.com/Owner/Repo.git?x=1#frag")
                .unwrap()
                .as_str(),
            "https://github.com/owner/repo"
        );
        assert_eq!(
            normalize_repo("git@github.com:Owner/Repo.git")
                .unwrap()
                .as_str(),
            "https://github.com/owner/repo"
        );
        assert_eq!(
            normalize_repo("ssh://git@github.com/Owner/Repo.git")
                .unwrap()
                .as_str(),
            "https://github.com/owner/repo"
        );
    }

    #[test]
    fn filters_dependency_kinds() {
        assert!(is_normal_dependency("normal"));
        assert!(is_normal_dependency("0"));
        assert!(!is_normal_dependency("dev"));
        assert!(!is_normal_dependency("build"));
        assert!(!is_normal_dependency("1"));
        assert!(!is_normal_dependency("2"));
    }

    #[test]
    fn sorts_pairs_by_combined_repo_downloads_descending() {
        let repo_a = RepoId("https://example.com/a".to_string());
        let repo_b = RepoId("https://example.com/b".to_string());
        let repo_c = RepoId("https://example.com/c".to_string());
        let repo_d = RepoId("https://example.com/d".to_string());

        let mut edges = RepoEdges::new();
        edges.insert(
            (repo_a.clone(), repo_b.clone()),
            vec![test_witness("a", "b")],
        );
        edges.insert(
            (repo_b.clone(), repo_a.clone()),
            vec![test_witness("b", "a")],
        );
        edges.insert(
            (repo_c.clone(), repo_d.clone()),
            vec![test_witness("c", "d")],
        );
        edges.insert(
            (repo_d.clone(), repo_c.clone()),
            vec![test_witness("d", "c")],
        );

        let repo_downloads =
            HashMap::from([(repo_a, 10), (repo_b, 20), (repo_c, 100), (repo_d, 200)]);

        let pairs = find_reciprocal_pairs(edges, &repo_downloads);

        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].repo_a.as_str(), "https://example.com/c");
        assert_eq!(pairs[0].repo_b.as_str(), "https://example.com/d");
        assert_eq!(pairs[0].repo_a_downloads + pairs[0].repo_b_downloads, 300);
        assert_eq!(pairs[1].repo_a_downloads + pairs[1].repo_b_downloads, 30);
    }

    #[test]
    fn fixture_finds_one_reciprocal_pair() {
        let dir = tempdir().unwrap();
        let dump = dir.path().join("db-dump.tar.gz");
        write_fixture_dump(&dump);

        let pairs = scan_dump(&ScanOptions {
            dump_path: dump,
            witness_limit: 5,
        })
        .unwrap();

        assert_eq!(pairs.len(), 1);
        let pair = &pairs[0];
        assert_eq!(pair.repo_a.as_str(), "https://github.com/example/repo-a");
        assert_eq!(pair.repo_b.as_str(), "https://github.com/example/repo-b");
        assert_eq!(pair.repo_a_downloads, 1_200);
        assert_eq!(pair.repo_b_downloads, 7_800);
        assert_eq!(pair.a_to_b.len(), 1);
        assert_eq!(pair.b_to_a.len(), 1);
        assert_eq!(pair.a_to_b[0].from_crate, "a-core");
        assert_eq!(pair.a_to_b[0].to_crate, "b-core");
        assert_eq!(pair.b_to_a[0].from_crate, "b-util");
        assert_eq!(pair.b_to_a[0].to_crate, "a-macros");

        let output = format_text(&pairs, 5);
        assert!(output.contains("https://github.com/example/repo-a <-> https://github.com/example/repo-b (9,000 downloads)\n"));
        assert!(output.contains("  ->\n    a-core 0.1.0 -> b-core\n"));
        assert!(output.contains("  <-\n    a-macros <- b-util 1.1.0\n"));
    }

    fn write_fixture_dump(path: &Path) {
        let file = File::create(path).unwrap();
        let encoder = GzEncoder::new(file, Compression::default());
        let mut tar = Builder::new(encoder);

        append_file(
            &mut tar,
            "crates.csv",
            "\
id,name,repository
1,a-core,https://github.com/example/repo-a
2,a-macros,https://github.com/example/repo-a.git
3,b-core,git@github.com:example/repo-b.git
4,b-util,https://github.com/example/repo-b
5,c-dev-only,https://github.com/example/repo-c
",
        );
        append_file(
            &mut tar,
            "versions.csv",
            "\
id,crate_id,num,created_at,yanked
10,1,0.1.0,2024-01-01 00:00:00,false
11,1,0.2.0,2024-02-01 00:00:00,true
20,2,0.1.0,2024-01-01 00:00:00,false
30,3,1.0.0,2024-01-01 00:00:00,false
40,4,1.1.0,2024-01-01 00:00:00,false
50,5,1.0.0,2024-01-01 00:00:00,false
",
        );
        append_file(
            &mut tar,
            "crate_downloads.csv",
            "\
crate_id,downloads
1,1000
2,200
3,7000
4,800
5,100
",
        );
        append_file(
            &mut tar,
            "dependencies.csv",
            "\
id,version_id,crate_id,kind
100,10,3,normal
101,40,2,normal
102,30,1,dev
103,10,2,normal
104,50,1,build
",
        );

        tar.finish().unwrap();
        let encoder = tar.into_inner().unwrap();
        encoder.finish().unwrap();
    }

    fn append_file(tar: &mut Builder<GzEncoder<File>>, path: &str, contents: &str) {
        let mut header = Header::new_gnu();
        header.set_size(contents.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, path, contents.as_bytes())
            .unwrap();
    }

    fn test_witness(from: &str, to: &str) -> Witness {
        Witness {
            from_crate: from.to_string(),
            from_version: "1.0.0".to_string(),
            to_crate: to.to_string(),
        }
    }
}
