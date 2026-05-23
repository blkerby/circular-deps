use std::path::PathBuf;

use anyhow::Result;
use circular_deps::{ScanOptions, format_text, scan_dump};
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    version,
    about = "Find reciprocal repository dependencies among crates.io crates"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Scan a crates.io database dump.
    Scan {
        /// Path to db-dump.tar.gz from https://static.crates.io/db-dump.tar.gz.
        #[arg(long)]
        dump: PathBuf,

        /// Maximum witness crate edges to print per direction.
        #[arg(long, default_value_t = 5)]
        witness_limit: usize,

        /// Limit the number of download-sorted repo pairs considered before verification.
        #[arg(long)]
        limit_pairs: Option<usize>,

        /// Use blobless Git clones to keep only witnesses whose crates still exist in the current repo.
        #[arg(long)]
        verify_current_github: bool,

        /// Directory used for blobless Git checkouts when --verify-current-github is set.
        #[arg(long, default_value = ".repo-cache")]
        repo_cache: PathBuf,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Scan {
            dump,
            witness_limit,
            limit_pairs,
            verify_current_github,
            repo_cache,
        } => {
            let pairs = scan_dump(&ScanOptions {
                dump_path: dump,
                witness_limit,
                limit_pairs,
                verify_current_github,
                repo_cache,
            })?;
            print!("{}", format_text(&pairs, witness_limit));
        }
    }

    Ok(())
}
