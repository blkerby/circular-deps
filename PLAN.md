# Rust crates.io Reciprocal Repository Dependency Finder

## Goal

Build a small Rust CLI that finds pairs of source repositories where crates
published on crates.io depend on each other through normal Cargo dependencies.

The target pattern is:

- repository A publishes one or more crates
- repository B publishes one or more crates
- a crate from repository A has a normal dependency on a crate from repository B
- a crate from repository B has a normal dependency on a crate from repository A

Only direct, regular dependencies count. Ignore dev-dependencies and
build-dependencies. Do not detect larger cycles.

## Data Source

Use the crates.io database dump, not live API calls and not the registry index.

The latest dump is published at:

<https://static.crates.io/db-dump.tar.gz>

The dump is a tarball of CSV files representing crates.io database tables. The
implementation should validate the CSV headers at runtime or during an
initialization step, because schema details can change over time.

The expected relevant tables are:

- `crates.csv`
  - crate id
  - crate name
  - repository URL, if known
- `versions.csv`
  - version id
  - crate id
  - version number
  - yanked flag
  - published timestamp or created timestamp
- `dependencies.csv`
  - dependency id
  - depending version id
  - dependency crate id or dependency crate name
  - dependency kind
  - optional flag
  - target information, if any

If the dump represents dependency target crates by name rather than id, build a
`crate_name -> crate_id` lookup from `crates.csv`.

## Scope Decisions

Use the latest non-yanked version of each crate by default.

Rationale: repository metadata lives at the crate level, while dependencies are
versioned. Using the latest non-yanked version gives one current dependency
view per crate and avoids counting obsolete historical relationships by default.

Support these future flags, but they are not required for the first working
version:

- `--include-yanked`
- `--all-versions`
- `--min-downloads`
- `--format json`

For the first version, text output is enough.

## Repository Normalization

Many crates list equivalent repository URLs in different forms. Normalize before
building the repository graph.

Rules:

- trim whitespace
- remove URL fragments and query strings
- remove trailing slashes
- strip a trailing `.git`
- normalize `git+https://` to `https://`
- normalize common GitHub SSH forms:
  - `git@github.com:owner/repo.git`
  - `ssh://git@github.com/owner/repo.git`
- lowercase GitHub host, owner, and repo
- represent GitHub repos as `https://github.com/owner/repo`
- keep non-GitHub HTTPS URLs in a normalized-but-conservative form
- reject missing, empty, malformed, or non-repository-looking values

Do not infer repositories from homepage, documentation, authors, or crate names
in the first version. If a crate has no usable repository URL, exclude it from
repo-level analysis.

## Processing Pipeline

1. Download or accept a path to the crates.io database dump.

   Preferred CLI:

   ```text
   circular-deps scan --dump ./db-dump.tar.gz
   ```

   Optional later command:

   ```text
   circular-deps fetch --output ./db-dump.tar.gz
   ```

2. Open the tarball and stream the required CSV files.

   Avoid extracting the whole dump unless that is simpler for the first version.
   The relevant tables should fit comfortably in memory for a developer machine,
   but the design should avoid storing unused columns.

3. Load crates.

   Build:

   - `crate_id -> CrateInfo { name, normalized_repo }`
   - `crate_name -> crate_id`
   - `repo -> Vec<crate_id>`

   Crates without a normalized repository remain in `crate_id -> CrateInfo`,
   but they will not produce repository edges.

4. Select versions.

   Build:

   - `version_id -> crate_id`
   - `crate_id -> selected_version_id`

   Selection rule:

   - ignore yanked versions by default
   - choose the newest remaining version by published or created timestamp
   - if timestamps are unavailable or unreliable, fall back to semantic version
     ordering with the `semver` crate

5. Load dependencies.

   For rows whose `version_id` is a selected version:

   - keep only dependency kind `normal`
   - ignore dependency kind `dev`
   - ignore dependency kind `build`
   - resolve the dependency target to a crate id
   - skip unresolved dependency targets

   Produce direct crate edges:

   ```text
   from_crate_id -> to_crate_id
   ```

6. Convert crate edges to repository edges.

   For each crate edge:

   - get source crate repository
   - get target crate repository
   - skip if either repository is unknown
   - skip if source repository equals target repository
   - insert `repo_a -> repo_b`
   - retain witness crate edges for reporting

7. Find reciprocal repository pairs.

   For every repository edge `A -> B`, check whether `B -> A` exists.

   Report the pair once using a stable ordering, such as lexicographic order of
   normalized repository URLs.

## Output

Default text output should be easy to inspect and grep.

Example:

```text
https://github.com/example/repo-a <-> https://github.com/example/repo-b
  repo-a-crate 0.3.1 -> repo-b-core 1.2.0
  repo-b-utils 1.4.0 -> repo-a-macros 0.3.1
```

Include enough witness edges to prove the reciprocal relationship. If many crate
edges exist between the same two repositories, cap the default display and show
a count:

```text
  ... 14 more A -> B edges
  ... 3 more B -> A edges
```

## Data Structures

Suggested internal types:

```rust
struct CrateInfo {
    id: u64,
    name: String,
    repo: Option<RepoId>,
}

struct VersionInfo {
    id: u64,
    crate_id: u64,
    num: String,
    published_at: Option<DateTime<Utc>>,
    yanked: bool,
}

struct CrateEdge {
    from_crate: u64,
    from_version: u64,
    to_crate: u64,
}

#[derive(Clone, Eq, PartialEq, Hash, Ord, PartialOrd)]
struct RepoId(String);

struct RepoEdgeWitness {
    from_crate: u64,
    from_version: u64,
    to_crate: u64,
}
```

Core maps:

```rust
HashMap<u64, CrateInfo>              // crate id -> crate info
HashMap<String, u64>                 // crate name -> crate id
HashMap<u64, VersionInfo>            // selected version id -> version info
HashMap<u64, u64>                    // crate id -> selected version id
HashMap<(RepoId, RepoId), Vec<Witness>>
```

## Crate Dependencies

Recommended Rust dependencies:

- `clap` for CLI parsing
- `anyhow` for top-level errors
- `thiserror` if a richer library error type becomes useful
- `serde` for CSV row structs
- `csv` for reading dump CSV files
- `tar` and `flate2` for reading `db-dump.tar.gz`
- `url` for repository URL parsing
- `chrono` for timestamps
- `semver` for fallback version ordering
- `indexmap` if deterministic output ordering is easier with ordered maps

No graph library is needed for the first version because reciprocal pair
detection is just a reverse-edge lookup.

## Testing Plan

Unit tests:

- repository URL normalization
- version selection ignores yanked versions
- dependency filtering excludes `dev` and `build`
- dependency target resolution by crate id or name
- reciprocal pair detection reports each pair once
- self-repository edges are ignored

Fixture integration test:

- create tiny CSV fixtures for `crates`, `versions`, and `dependencies`
- include two repositories with reciprocal normal dependencies
- include one dev-dependency that would create a false positive if counted
- include one same-repository dependency that must be ignored
- assert exactly one reciprocal repository pair is reported

## Implementation Milestones

1. Create CLI skeleton.

   Commands:

   ```text
   circular-deps scan --dump PATH
   ```

2. Implement dump reader.

   Read required CSV files from `.tar.gz` and deserialize only needed columns.

3. Implement repository normalization.

   Add focused tests before wiring it into the scan.

4. Implement latest non-yanked version selection.

5. Implement dependency filtering and crate-edge construction.

6. Implement repository-edge construction and witness storage.

7. Implement reciprocal pair detection and text output.

8. Add fixture-based integration test.

9. Run against a current dump and inspect the first results manually.

## Known Limitations

- Repository URL metadata is user-provided and may be missing, stale, or
  incorrect.
- Multiple crates from one repository are treated as one repository node even if
  the repository is not actually a Cargo workspace.
- Only latest non-yanked versions are analyzed by default, so historical
  reciprocal relationships are not reported.
- Target-specific normal dependencies are included. This is intentional for the
  first version because they are still regular dependencies, but a later flag
  could filter by target.
- Optional normal dependencies are included. A later flag could exclude optional
  dependencies if desired.
