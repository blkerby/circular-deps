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
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Scan {
            dump,
            witness_limit,
        } => {
            let pairs = scan_dump(&ScanOptions {
                dump_path: dump,
                witness_limit,
            })?;
            print!("{}", format_text(&pairs, witness_limit));
        }
    }

    Ok(())
}
