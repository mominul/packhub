use std::{env::args, net::SocketAddr};

use dotenvy::{dotenv, var};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
};
use tokio_cron_scheduler::{Job, JobScheduler};
use tracing::{Level, info, error};
use tracing_subscriber::{filter::Targets, prelude::*};

use packhub::{app, cron::run_cron_job, state::AppState};

#[tokio::main]
async fn main() {
    let filter = Targets::new()
        .with_target("tower_http", Level::TRACE)
        .with_target("packhub", Level::TRACE)
        .with_default(Level::INFO);

    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(filter)
        .init();

    if dotenv().is_err() {
        info!("No .env file found");
    }

    let mut generate_keys = false;

    if args().len() > 1 {
        let arg = args().nth(1).unwrap();

        if arg == "--generate-keys" {
            generate_keys = true;
        }
    }

    let state = AppState::initialize(generate_keys).await;

    // Run the cron job to update platform detection data at startup
    run_cron_job(state.clone()).await;

    let cron = JobScheduler::new().await.unwrap();

    let state2 = state.clone();

    cron.add(
        Job::new_async("1 1 1 * * * *", move |_uuid, _l| {
            let state2 = state2.clone();
            Box::pin(async move {
                info!("Running cron job: Updating platform detection data");
                run_cron_job(state2).await;
                info!("Finished cron job: Updating platform detection data");
            })
        })
        .unwrap(),
    )
    .await
    .unwrap();

    cron.start().await.unwrap();

    let http_addr: SocketAddr = format!("0.0.0.0:{}", var("PACKHUB_HTTP_PORT").unwrap())
        .parse()
        .unwrap();

    info!("listening on {}", http_addr);

    let listener = TcpListener::bind(http_addr).await.unwrap();

    axum::serve(listener, app(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .unwrap();
}

async fn shutdown_signal() {
    let mut sigterm = match signal(SignalKind::terminate()) {
        Ok(sigterm) => sigterm,
        Err(err) => {
            error!(error = %err, "failed to install SIGTERM handler");
            std::future::pending::<()>().await;
            return;
        }
    };

    tokio::select! {
        _ = sigterm.recv() => {},
        _ = tokio::signal::ctrl_c() => {},
    }

    info!("shutting down");
}
