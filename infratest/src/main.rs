use anyhow::{Result, anyhow};

use crate::{distro::Distro, infra::InfraTest};

mod cleanup;
mod containers;
mod distro;
mod infra;

const DEFAULT_REMOTE: &str = "https://packhub.dev";

const USAGE: &str = "\
Usage: infratest [--remote [URL]]

Options:
  --remote [URL]  Test the distros against a deployed server instead of
                  local containers (default URL: https://packhub.dev)
  -h, --help      Print this help";

/// Returns the remote server URL to test against, or `None` to test local containers.
fn parse_args() -> Option<String> {
    let mut remote = None;
    let mut args = std::env::args().skip(1).peekable();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "--remote" => {
                let url = args
                    .next_if(|next| !next.starts_with('-'))
                    .unwrap_or_else(|| DEFAULT_REMOTE.to_owned());
                remote = Some(url);
            }
            _ if arg.starts_with("--remote=") => {
                remote = Some(arg["--remote=".len()..].to_owned());
            }
            _ => {
                eprintln!("Unknown argument: {arg}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    remote.map(|url| url.trim_end_matches('/').to_owned())
}

#[tokio::main]
async fn main() {
    let remote = parse_args();

    // Containers left behind by earlier runs that were killed hard (e.g. SIGKILL).
    cleanup::remove_stale().await;

    // Run in a separate task so a panic surfaces as a JoinError and cleanup still runs.
    let mut task = tokio::spawn(run(remote));

    let result = tokio::select! {
        joined = &mut task => joined
            .map_err(|e| anyhow!("infratest panicked: {e}"))
            .and_then(|result| result),
        _ = cleanup::shutdown_signal() => {
            println!("\nInterrupted, cleaning up...");

            // A second Ctrl-C force-quits instead of being swallowed by our handler.
            tokio::spawn(async {
                let _ = tokio::signal::ctrl_c().await;
                eprintln!("Forced exit, containers may be left behind");
                std::process::exit(130);
            });

            task.abort();
            // Let the aborted task drop its containers.
            let _ = task.await;
            Err(anyhow!("Interrupted"))
        }
    };

    // Runs on every exit path: success, error, panic and interrupt.
    cleanup::remove_session().await;

    // Exit explicitly instead of returning: returning shuts the tokio runtime down,
    // and a testcontainers `ContainerAsync` dropped during shutdown blocks forever
    // waiting on Docker I/O the stopped runtime can no longer drive. Everything has
    // already been removed by label above, so skipping those drops is safe.
    let code = match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Error: {e:#}");
            1
        }
    };
    std::process::exit(code);
}

async fn run(remote: Option<String>) -> Result<()> {
    let mut infra = match remote {
        Some(url) => {
            println!("Testing distros against {url}");
            InfraTest::remote(url).await?
        }
        None => {
            println!("Testing distros against local server containers");
            InfraTest::setup_infra().await?
        }
    };

    infra.add_distro(Distro::new(
        "single-pkg",
        "ubuntu",
        "24.04",
        "check_apt.sh",
        Some(&[("DIST", "ubuntu")]),
    ));

    infra.add_distro(Distro::new(
        "multi-pkg",
        "ubuntu",
        "24.04",
        "check_apt_multiple.sh",
        Some(&[("DIST", "ubuntu")]),
    ));

    infra.add_distro(Distro::new(
        "single-pkg",
        "debian",
        "12",
        "check_apt.sh",
        Some(&[("DIST", "debian")]),
    ));

    infra.add_distro(Distro::new(
        "multi-pkg",
        "debian",
        "12",
        "check_apt_multiple.sh",
        Some(&[("DIST", "debian")]),
    ));

    infra.add_distro(Distro::new(
        "single-pkg",
        "fedora",
        "42",
        "check_dnf.sh",
        None,
    ));

    infra.add_distro(Distro::new(
        "multi-pkg",
        "fedora",
        "42",
        "check_dnf_multiple.sh",
        None,
    ));

    infra.add_distro(Distro::new(
        "multi-pkg",
        "opensuse/tumbleweed",
        "latest",
        "check_zypper_multiple.sh",
        None,
    ));

    // Pre-release support tests
    infra.add_distro(Distro::new(
        "pre-release-pkg",
        "ubuntu",
        "25.04",
        "check_apt_pre.sh",
        None,
    ));

    infra.add_distro(Distro::new(
        "pre-release-pkg",
        "fedora",
        "42",
        "check_dnf_pre.sh",
        None,
    ));

    // Test rpm v1 support
    infra.add_distro(Distro::new(
        "v1-rpm",
        "fedora",
        "42",
        "check_dnf_v1.sh",
        None,
    ));

    infra.run_distros().await?;

    Ok(())
}
