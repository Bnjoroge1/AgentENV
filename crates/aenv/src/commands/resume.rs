use crate::client::Client;
use anyhow::Result;
use clap::Args as ClapArgs;

#[derive(ClapArgs)]
pub struct Args {
    #[arg(add = crate::commands::completion::add_paused_sandbox_candidates())]
    sandbox_id: String,
    /// TTL in seconds from now. Must be longer than the sandbox's current TTL.
    #[arg(long, default_value_t = super::DEFAULT_TIMEOUT_SECS)]
    timeout: u32,
    /// Attach a persistent volume while resuming using MOUNT_PATH=VOLUME_ID_OR_NAME (repeatable)
    #[arg(long = "volume", value_name = "MOUNT_PATH=VOLUME", action = clap::ArgAction::Append)]
    volumes: Vec<String>,
}

pub fn run(args: Args) -> Result<()> {
    let client = Client::from_env()?;
    let volume_mounts = super::start::parse_volume_mounts(&args.volumes)?;
    client.connect_sandbox(&args.sandbox_id, args.timeout, volume_mounts)?;
    println!("Resumed {}", args.sandbox_id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Args;
    use crate::commands::start::parse_volume_mounts;
    use clap::Parser;

    #[derive(Parser)]
    struct TestCli {
        #[command(flatten)]
        args: Args,
    }

    #[test]
    fn resume_without_volumes_parses() {
        let cli = TestCli::try_parse_from(["test", "sandbox-1"]).unwrap();
        assert!(cli.args.volumes.is_empty());
        assert!(parse_volume_mounts(&cli.args.volumes).unwrap().is_none());
    }

    #[test]
    fn resume_accepts_repeatable_volume_mounts() {
        let cli = TestCli::try_parse_from([
            "test",
            "sandbox-1",
            "--timeout",
            "120",
            "--volume",
            "/cache=repo-cache",
            "--volume",
            "/data=vol_123",
        ])
        .unwrap();
        assert_eq!(cli.args.timeout, 120);

        let mounts = parse_volume_mounts(&cli.args.volumes).unwrap().unwrap();
        assert_eq!(mounts.get("/cache"), Some(&"repo-cache".to_owned()));
        assert_eq!(mounts.get("/data"), Some(&"vol_123".to_owned()));
    }

    #[test]
    fn resume_rejects_invalid_volume_mount() {
        let cli = TestCli::try_parse_from(["test", "sandbox-1", "--volume", "cache"])
            .expect("clap accepts the raw value; validation happens at parse time");
        assert!(parse_volume_mounts(&cli.args.volumes).is_err());
    }
}
