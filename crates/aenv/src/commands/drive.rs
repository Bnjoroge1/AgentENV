use crate::client::{
    drives::{CreateDrive, Drive},
    Client,
};
use crate::output::{self, Format};
use anyhow::Result;
use clap::{Args as ClapArgs, Subcommand, ValueEnum};
use tabled::Tabled;

#[derive(ClapArgs)]
pub struct Args {
    #[command(subcommand)]
    cmd: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// Create a managed scratch drive with a fixed size.
    Create {
        /// Drive size in MiB (fixed at creation).
        #[arg(long = "size-mb", value_parser = parse_drive_size_mb)]
        size_mb: u64,
        /// Filesystem formatted inside the drive.
        #[arg(long, value_enum, default_value = "ext4")]
        filesystem: Filesystem,
        /// Delete the drive when its owning sandbox terminates.
        #[arg(long)]
        ephemeral: bool,
    },
    /// List managed drives.
    #[command(visible_alias = "ls")]
    List {
        #[arg(long, value_enum)]
        output: Option<Format>,
    },
    /// Inspect a managed drive by ID.
    Get { drive_id: String },
    /// Delete a managed drive by ID.
    Delete { drive_id: String },
}

fn parse_drive_size_mb(value: &str) -> std::result::Result<u64, String> {
    let size = value
        .parse::<u64>()
        .map_err(|_| "drive size must be a positive integer in MiB".to_string())?;
    (size > 0)
        .then_some(size)
        .ok_or_else(|| "drive size must be greater than zero".to_string())
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Filesystem {
    Ext4,
    None,
}

impl Filesystem {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ext4 => "ext4",
            Self::None => "none",
        }
    }
}

pub fn run(args: Args) -> Result<()> {
    let client = Client::from_env()?;
    match args.cmd {
        Sub::Create {
            size_mb,
            filesystem,
            ephemeral,
        } => {
            let drive = client.create_drive(&CreateDrive {
                size_mb,
                encrypted: true,
                filesystem: filesystem.as_str(),
                ephemeral,
            })?;
            println!("Created drive {}", drive.drive_id);
            Ok(())
        }
        Sub::List { output } => list(&client, output::resolve(output)),
        Sub::Get { drive_id } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&client.get_drive(&drive_id)?)?
            );
            Ok(())
        }
        Sub::Delete { drive_id } => {
            client.delete_drive(&drive_id)?;
            println!("Deleted drive {drive_id}");
            Ok(())
        }
    }
}

#[derive(Tabled)]
struct Row {
    #[tabled(rename = "DRIVE ID")]
    drive_id: String,
    #[tabled(rename = "SIZE MB")]
    size_mb: String,
    encrypted: String,
    filesystem: String,
    ephemeral: String,
    state: String,
    created_at: String,
}

fn list(client: &Client, format: Format) -> Result<()> {
    let drives = client.list_drives()?;
    output::render(format, &drives, |drive: &Drive| Row {
        drive_id: drive.drive_id.clone(),
        size_mb: drive.size_mb.to_string(),
        encrypted: drive.encrypted.to_string(),
        filesystem: drive.filesystem.clone(),
        ephemeral: drive.ephemeral.to_string(),
        state: drive.state.clone(),
        created_at: drive.created_at.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::parse_drive_size_mb;

    #[test]
    fn drive_size_must_be_positive() {
        assert_eq!(parse_drive_size_mb("1024").unwrap(), 1024);
        assert!(parse_drive_size_mb("0").is_err());
        assert!(parse_drive_size_mb("-1").is_err());
        assert!(parse_drive_size_mb("eight").is_err());
    }
}
