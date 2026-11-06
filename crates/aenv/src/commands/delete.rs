use crate::client::Client;
use anyhow::Result;
use clap::Args as ClapArgs;

#[derive(ClapArgs)]
pub struct Args {
    #[arg(add = crate::commands::completion::add_active_sandbox_candidates())]
    sandbox_id: String,
    /// Drop exclusive volume uppers instead of committing them.
    #[arg(long = "discard-volumes")]
    discard_volumes: bool,
}

pub fn run(args: Args) -> Result<()> {
    let client = Client::from_env()?;
    client.delete_sandbox_with_volume_policy(&args.sandbox_id, args.discard_volumes)?;
    println!("Deleted sandbox {}", args.sandbox_id);
    Ok(())
}
