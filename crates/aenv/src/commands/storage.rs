use crate::client::Client;
use crate::output::{self, Format};
use anyhow::Result;
use clap::{Args as ClapArgs, Subcommand};

#[derive(ClapArgs)]
pub struct Args {
    #[command(subcommand)]
    cmd: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// Report object storage health for the repository primary and fallback.
    Health {
        #[arg(long, value_enum)]
        output: Option<Format>,
    },
}

pub fn run(args: Args) -> Result<()> {
    let client = Client::from_env()?;
    match args.cmd {
        Sub::Health { output } => health(&client, output::resolve(output)),
    }
}

fn health(client: &Client, format: Format) -> Result<()> {
    let health = client.storage_health()?;
    match format {
        Format::Json => {
            serde_json::to_writer_pretty(std::io::stdout().lock(), &health)?;
            println!();
        }
        Format::Table => {
            println!("Primary: {}", output::dash(health.primary));
            println!("Fallback configured: {}", health.fallback_configured);
            println!(
                "Breaker open until: {}",
                output::dash(health.breaker_open_until)
            );
            println!("Last error: {}", output::dash(health.last_error));
            println!("Pending publishes: {}", health.pending_publishes);
        }
    }
    Ok(())
}
