use anyhow::{Result, bail};
use testcontainers_modules::{
    mongo::Mongo,
    testcontainers::{ContainerAsync, GenericImage},
};
use tokio::task::JoinSet;

use crate::{
    containers::{
        LOCAL_URL, server_health_check, setup_distro, setup_mongo_container, setup_server,
    },
    distro::{Distro, DistroError},
};

pub struct InfraTest {
    // Held only to keep the local containers alive; `None` when testing a remote server.
    #[allow(dead_code)]
    mongo: Option<ContainerAsync<Mongo>>,
    #[allow(dead_code)]
    server: Option<ContainerAsync<GenericImage>>,
    /// Base URL of the PackHub server the distro scripts fetch from.
    base_url: String,
    distro: JoinSet<Result<Distro>>,
}

impl InfraTest {
    pub(crate) async fn setup_infra() -> Result<Self> {
        // Run both setups concurrently in this task rather than as detached
        // `tokio::spawn` tasks, so cancelling the caller also cancels them and
        // drops any container they already started while the runtime is alive.
        let (mongo, server) = match tokio::try_join!(setup_mongo_container(), setup_server()) {
            Ok((mongo, server)) => (mongo, server),
            Err(err) => bail!("Failed to setup infrastructure: {err}"),
        };

        Ok(Self {
            mongo: Some(mongo),
            server: Some(server),
            base_url: LOCAL_URL.to_owned(),
            distro: JoinSet::new(),
        })
    }

    /// Test against an already deployed server instead of local containers.
    pub(crate) async fn remote(url: String) -> Result<Self> {
        server_health_check(&url).await?;

        Ok(Self {
            mongo: None,
            server: None,
            base_url: url,
            distro: JoinSet::new(),
        })
    }

    pub(crate) fn add_distro(&mut self, distro: Distro) {
        let base_url = self.base_url.clone();
        self.distro
            .spawn(async move { setup_distro(distro, base_url).await });
    }

    pub(crate) async fn run_distros(&mut self) -> Result<()> {
        let mut success = Vec::new();
        let mut failed = Vec::new();
        while let Some(result) = self.distro.join_next().await {
            match result {
                Ok(Ok(distro)) => success.push(distro),
                Ok(Err(err)) => {
                    match err.downcast::<DistroError>() {
                        Ok(err) => failed.push(err),
                        Err(e) => {
                            // Abort the remaining distros and wait for them, so their containers
                            // are dropped while the runtime is still running.
                            self.distro.shutdown().await;
                            bail!("Unexpected error in running distro: {e:#}")
                        }
                    };
                }
                Err(err) => {
                    // Abort the remaining distros and wait for them, so their containers
                    // are dropped while the runtime is still running.
                    self.distro.shutdown().await;
                    bail!("Distro task failed: {err}")
                }
            };
        }

        println!();

        for distro in success {
            println!(
                "Successfully ran distro {}({}:{})",
                distro.name, distro.image, distro.tag
            );
        }

        if !failed.is_empty() {
            println!();
            for err in failed {
                println!(
                    "Failed to run distro {}({}:{}) exit code: {}",
                    err.distro.name, err.distro.image, err.distro.tag, err.code
                );
            }
            bail!("Failed to run distros");
        }

        Ok(())
    }
}
