//! `aenv usage <sandbox>` — host-measured resource usage of one sandbox.
//!
//! Counters are cumulative and monotonic within one `meterGeneration`. Bill a
//! period by differencing two readings taken at its boundaries: this command
//! prints the current reading, so a caller that needs a period reads it at the
//! start and again at the end.
//!
//! The numbers come from the host (`/proc/<firecracker pid>`), never from the
//! guest. `Resident` includes clean pages shared with sibling clones of the
//! same image; `Private` is the marginal host memory this sandbox holds.

use crate::client::Client;
use anyhow::Result;
use clap::Args as ClapArgs;

#[derive(ClapArgs)]
pub struct Args {
    #[arg(add = crate::commands::completion::add_running_sandbox_candidates())]
    sandbox_id: String,
    /// Print the raw API response instead of a table
    #[arg(long, value_name = "FORMAT", value_parser = ["json"])]
    output: Option<String>,
}

pub fn run(args: Args) -> Result<()> {
    let client = Client::from_env()?;
    let usage = client.get_sandbox_usage(&args.sandbox_id)?;

    if args.output.as_deref() == Some("json") {
        println!("{}", serde_json::to_string_pretty(&usage)?);
        return Ok(());
    }

    let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
    println!("Sandbox:            {}", usage.sandbox_id);
    println!("State:              {}", usage.state);
    println!(
        "Meter generation:   {} (version {})",
        usage.meter_generation, usage.meter_version
    );
    println!("Started:            {}", usage.started_at);
    println!("Sampled:            {}", usage.sampled_at);
    println!(
        "Running time:       {:.1} s",
        usage.running_ms as f64 / 1000.0
    );
    println!(
        "Configured:         {} vCPU, {} MiB",
        usage.vcpu_count, usage.configured_memory_mib
    );
    println!();
    println!("CPU (host VMM):");
    println!(
        "  Total:            {:.3} s",
        usage.cpu.usage_usec as f64 / 1_000_000.0
    );
    println!(
        "  User / System:    {:.3} s / {:.3} s",
        usage.cpu.user_usec as f64 / 1_000_000.0,
        usage.cpu.system_usec as f64 / 1_000_000.0
    );
    println!(
        "  Guest execution:  {:.3} s",
        usage.cpu.guest_usec as f64 / 1_000_000.0
    );
    println!();
    println!("Memory:");
    println!(
        "  Resident now:     {:.1} MiB",
        mib(usage.memory.resident_bytes)
    );
    println!(
        "  Private now:      {:.1} MiB",
        mib(usage.memory.private_bytes)
    );
    println!(
        "  Peak resident:    {:.1} MiB",
        mib(usage.memory.peak_resident_bytes)
    );
    println!(
        "  Resident integral:{:>14} MiB*s",
        byte_seconds_to_mib_seconds(&usage.memory.resident_byte_seconds)
    );
    println!(
        "  Private integral: {:>14} MiB*s",
        byte_seconds_to_mib_seconds(&usage.memory.private_byte_seconds)
    );
    if let Some(balloon) = &usage.memory.balloon {
        println!();
        println!("Balloon:");
        println!("  Policy / mode:    {} / {}", balloon.policy, balloon.mode);
        println!(
            "  Target / observed: {} MiB / {} MiB",
            balloon.target_mib, balloon.observed_target_mib
        );
        match balloon.actual_mib {
            Some(actual) => println!("  Actual:           {} MiB", actual),
            None => println!("  Actual:           unmeasured"),
        }
        println!("  Stats available:  {}", balloon.stats_available);
    }
    println!();
    println!("Sampling:");
    println!(
        "  Interval / samples: {} ms / {} ({} failed, {} late, max gap {} ms)",
        usage.sampling.interval_ms,
        usage.sampling.samples,
        usage.sampling.failed_samples,
        usage.sampling.late_samples,
        usage.sampling.max_gap_ms
    );
    if usage.sampling.degraded {
        println!("  DEGRADED: sampling gaps exceeded tolerance; usage may undercount");
    }
    Ok(())
}

/// Convert a decimal byte-second string to MiB-seconds with three decimals.
fn byte_seconds_to_mib_seconds(value: &str) -> String {
    match value.parse::<u128>() {
        Ok(bytes) => format!("{:.3}", bytes as f64 / (1024.0 * 1024.0)),
        Err(_) => value.to_string(),
    }
}
