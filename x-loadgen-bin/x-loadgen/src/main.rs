//! `x-loadgen` binary: parse a basic command and dispatch it.

use anyhow::Result;
use mimalloc::MiMalloc;
use std::process::ExitCode;
use x_loadgen::cli;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() -> Result<ExitCode> {
    let cli = cli::parse();
    cli::run(cli)
}
