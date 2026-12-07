//! `unbound-installer-cli` 二进制入口。

use std::process::ExitCode;

use clap::Parser;
use unbound_installer_cli::{Cli, run_cli};

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run_cli(cli) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            err.exit_code().into()
        }
    }
}
