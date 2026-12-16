//! Removes the Docker containers created by infratest.
//!
//! Every container infratest starts carries [`LABEL`] and a per-run [`SESSION_LABEL`].
//! Cleanup removes containers by label through the Docker API instead of relying on
//! testcontainers' `Drop`, which does not run on signals and is unreliable for
//! containers owned by tasks that are aborted during runtime shutdown.

use std::{
    collections::HashMap,
    sync::OnceLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use testcontainers_modules::testcontainers::bollard::{
    Docker,
    errors::Error,
    query_parameters::{ListContainersOptionsBuilder, RemoveContainerOptionsBuilder},
};
use tokio::{task::JoinSet, time::sleep};

/// Label present on every container created by infratest.
pub(crate) const LABEL: &str = "packhub.infratest";
/// Label identifying the containers created by the current run.
pub(crate) const SESSION_LABEL: &str = "packhub.infratest.session";

/// Unique identifier of the current run.
pub(crate) fn session_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        format!("{}-{secs}", std::process::id())
    })
}

/// Removes containers left behind by earlier runs that could not clean up after
/// themselves (e.g. killed with SIGKILL).
pub(crate) async fn remove_stale() {
    remove_by_label(LABEL.to_owned(), "stale").await;
}

/// Removes every container created by the current run.
pub(crate) async fn remove_session() {
    remove_by_label(format!("{SESSION_LABEL}={}", session_id()), "session").await;
}

/// Resolves when the process receives SIGINT (Ctrl-C) or SIGTERM.
pub(crate) async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(e) => {
                eprintln!("cleanup: failed to listen for SIGTERM: {e}");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// How many times cleanup is attempted before giving up.
const ATTEMPTS: u32 = 5;

/// Force-removes (with their anonymous volumes) all containers matching `label`.
///
/// Docker Desktop can answer transient 500s under load, so each attempt that
/// fails is retried with exponential backoff (1s, 2s, 4s, 8s).
///
/// Best-effort: errors are reported but never propagated, so it is safe to call
/// on every exit path and more than once.
async fn remove_by_label(label: String, kind: &str) {
    let docker = match Docker::connect_with_defaults() {
        Ok(docker) => docker,
        Err(e) => {
            eprintln!("cleanup: failed to connect to Docker: {e}");
            return;
        }
    };

    let mut removed = 0;
    for attempt in 1..=ATTEMPTS {
        match try_remove(&docker, &label).await {
            Ok(count) => {
                removed += count;
                break;
            }
            Err((count, e)) => {
                removed += count;
                if attempt == ATTEMPTS {
                    eprintln!(
                        "cleanup: giving up on {kind} containers after {ATTEMPTS} attempts: {e}"
                    );
                } else {
                    let delay = Duration::from_secs(1 << (attempt - 1));
                    eprintln!(
                        "cleanup: attempt {attempt}/{ATTEMPTS} failed ({e}), retrying in {delay:?}"
                    );
                    sleep(delay).await;
                }
            }
        }
    }

    if removed > 0 {
        println!("cleanup: removed {removed} {kind} container(s)");
    }
}

/// One cleanup pass: lists the matching containers and removes them concurrently.
///
/// Returns the number removed, or on failure the number removed so far plus the
/// first error encountered.
async fn try_remove(docker: &Docker, label: &str) -> Result<usize, (usize, Error)> {
    let filters = HashMap::from([("label".to_owned(), vec![label.to_owned()])]);
    let options = ListContainersOptionsBuilder::new()
        .all(true)
        .filters(&filters)
        .build();

    let containers = docker
        .list_containers(Some(options))
        .await
        .map_err(|e| (0, e))?;

    let mut removals = JoinSet::new();
    for id in containers.into_iter().filter_map(|c| c.id) {
        let docker = docker.clone();
        removals.spawn(async move {
            let options = RemoveContainerOptionsBuilder::new()
                .force(true)
                .v(true)
                .build();
            docker.remove_container(&id, Some(options)).await
        });
    }

    let mut removed = 0;
    let mut first_error = None;
    while let Some(joined) = removals.join_next().await {
        match joined {
            Ok(Ok(())) => removed += 1,
            // Already gone, e.g. removed by testcontainers' Drop.
            Ok(Err(Error::DockerResponseServerError {
                status_code: 404, ..
            })) => {}
            Ok(Err(e)) => {
                first_error.get_or_insert(e);
            }
            Err(e) => eprintln!("cleanup: removal task failed: {e}"),
        }
    }

    match first_error {
        Some(e) => Err((removed, e)),
        None => Ok(removed),
    }
}
