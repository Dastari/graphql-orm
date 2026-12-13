use std::process::Command;
use std::time::{Duration, Instant};

pub(crate) const POSTGRES_IMAGE: &str =
    "postgres:17-alpine@sha256:d3244e8ce3f165ee3c93d9c4a4b1d0fe48b3a89e2287b717fdcbbde92d405065";
pub(crate) const POSTGRES_16_IMAGE: &str =
    "postgres:16-alpine@sha256:f377d590e5474681d4d7838635031a2b50647923b7abfa803ce9b5ff35d5c663";
const READINESS_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct OwnedPostgres {
    container_id: String,
    owner_token: String,
    pub(crate) url: String,
    cleaned: bool,
}

impl OwnedPostgres {
    #[allow(dead_code)] // Some integration binaries use only PostgreSQL 16.
    pub(crate) fn start(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        Self::start_image(label, POSTGRES_IMAGE)
    }

    #[allow(dead_code)] // Only fixtures that exercise PostgreSQL 16 use this image.
    pub(crate) fn start_postgres_16(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        Self::start_image(label, POSTGRES_16_IMAGE)
    }

    fn start_image(label: &str, image: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let (mut owned, password, database) = Self::launch(label, image)?;
        let deadline = Instant::now() + READINESS_TIMEOUT;
        while Instant::now() < deadline {
            // The image's initialization server accepts Unix sockets before the
            // final server listens on TCP.
            let ready = Command::new("docker")
                .args([
                    "exec",
                    &owned.container_id,
                    "pg_isready",
                    "-h",
                    "127.0.0.1",
                    "-t",
                    "1",
                    "-U",
                    "graphql_orm_owner",
                    "-d",
                    &database,
                ])
                .output()?;
            if ready.status.success() {
                owned.url = owned.loopback_url(&password, &database)?;
                std::thread::sleep(Duration::from_millis(500));
                return Ok(owned);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Err(format!(
            "owned PostgreSQL container {} did not accept TCP connections within {READINESS_TIMEOUT:?}",
            owned.container_id
        )
        .into())
    }

    /// Wait for an authenticated connection through Docker's published port.
    #[allow(dead_code)] // The other integration binaries use the synchronous fixture API.
    pub(crate) async fn start_ready(
        label: &str,
        image: &str,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        use graphql_orm::sqlx::{Connection, PgConnection};

        let (mut owned, password, database) = Self::launch(label, image)?;
        owned.url = owned.loopback_url(&password, &database)?;
        tokio::time::timeout(READINESS_TIMEOUT, async {
            let mut retry = tokio::time::interval(Duration::from_millis(250));
            loop {
                retry.tick().await;
                if let Ok(connection) = PgConnection::connect(&owned.url).await {
                    return connection.close().await;
                }
            }
        })
        .await
        .map_err(|_| "owned PostgreSQL did not accept a connection on its published port")??;
        Ok(owned)
    }

    fn launch(
        label: &str,
        image: &str,
    ) -> Result<(Self, String, String), Box<dyn std::error::Error>> {
        for variable in [
            "DATABASE_URL",
            "TEST_DATABASE_URL",
            "MSSQL_TEST_DATABASE_URL",
        ] {
            if std::env::var_os(variable).is_some_and(|value| !value.is_empty()) {
                return Err(
                    format!("refusing ambient {variable}; this test owns its database").into(),
                );
            }
        }
        let owner_token = graphql_orm::uuid::Uuid::new_v4().simple().to_string();
        let name = format!("graphql-orm-{label}-{owner_token}");
        let password = format!("pg_{owner_token}");
        let database = format!("graphql_orm_{owner_token}");
        let output = Command::new("docker")
            .args([
                "run",
                "--detach",
                "--rm",
                "--name",
                &name,
                "--label",
                &format!("graphql-orm.test-owner={owner_token}"),
                "--memory",
                "4g",
                "--memory-swap",
                "4g",
                "--publish",
                "127.0.0.1::5432",
                "--env",
                "POSTGRES_USER=graphql_orm_owner",
                "--env",
                &format!("POSTGRES_PASSWORD={password}"),
                "--env",
                &format!("POSTGRES_DB={database}"),
                image,
            ])
            .output()?;
        if !output.status.success() {
            return Err(format!(
                "failed to start owned PostgreSQL: {}",
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        let container_id = String::from_utf8(output.stdout)?.trim().to_owned();
        if container_id.is_empty() {
            return Err("docker did not return the owned PostgreSQL container ID".into());
        }
        let owned = Self {
            container_id,
            owner_token,
            url: String::new(),
            cleaned: false,
        };
        Ok((owned, password, database))
    }

    fn loopback_url(
        &self,
        password: &str,
        database: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let port_output = Command::new("docker")
            .args(["port", &self.container_id, "5432/tcp"])
            .output()?;
        let ports = String::from_utf8(port_output.stdout)?;
        let port = ports
            .lines()
            .find_map(|line| line.strip_prefix("127.0.0.1:"))
            .ok_or("owned PostgreSQL was not loopback-published")?;
        Ok(format!(
            "postgres://graphql_orm_owner:{password}@127.0.0.1:{port}/{database}"
        ))
    }

    /// Keep the exact owned container alive as long as any pool clone exists.
    /// Pool options retain the callback and its guard; there is no pool/guard cycle.
    #[allow(dead_code)] // Shared by integration binaries that also use explicit guards.
    pub(crate) async fn pool(
        label: &str,
        max_connections: u32,
    ) -> Result<graphql_orm::sqlx::PgPool, Box<dyn std::error::Error>> {
        Self::pool_image(label, max_connections, POSTGRES_IMAGE).await
    }

    #[allow(dead_code)]
    pub(crate) async fn postgis_pool(
        label: &str,
    ) -> Result<graphql_orm::sqlx::PgPool, Box<dyn std::error::Error>> {
        Self::pool_image(
            label,
            5,
            "postgis/postgis:17-3.5@sha256:01a6a70e41e6c4467c8f55f6063555ed72db2d6662cd0d571040d42eadaeb6f6",
        )
        .await
    }

    async fn pool_image(
        label: &str,
        max_connections: u32,
        image: &str,
    ) -> Result<graphql_orm::sqlx::PgPool, Box<dyn std::error::Error>> {
        let owned = std::sync::Arc::new(Self::start_image(label, image)?);
        let url = owned.url.clone();
        let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
            .max_connections(max_connections)
            .after_connect(move |_, _| {
                let guard = owned.clone();
                Box::pin(async move {
                    drop(guard);
                    Ok(())
                })
            })
            .connect(&url)
            .await?;
        Ok(pool)
    }

    /// Write a file that only the server can read into its data directory.
    #[allow(dead_code)] // Only the client TLS contracts configure certificates.
    pub(crate) fn write_data_file(
        &self,
        name: &str,
        contents: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Write;

        let mut child = Command::new("docker")
            .args(["exec", "--interactive", "--user", "postgres"])
            .arg(&self.container_id)
            .args(["sh", "-c", "umask 077 && cat > \"$PGDATA/$1\"", "sh", name])
            .stdin(std::process::Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .ok_or("docker exec has no standard input")?
            .write_all(contents.as_bytes())?;
        if child.wait()?.success() {
            Ok(())
        } else {
            Err(format!("failed to write {name} into the owned PostgreSQL").into())
        }
    }

    /// The server's log so far, for tests that enable statement logging.
    #[allow(dead_code)]
    pub(crate) fn logs(&self) -> Result<String, Box<dyn std::error::Error>> {
        let output = Command::new("docker")
            .args(["logs", &self.container_id])
            .output()?;
        Ok(format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }

    #[allow(dead_code)] // Integration binaries can also rely on the drop guard.
    pub(crate) fn cleanup(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if !self.has_exact_owned_identity() {
            return Err("refusing to clean up PostgreSQL without exact owned identity".into());
        }
        let removed = Command::new("docker")
            .args(["rm", "--force", "--volumes", &self.container_id])
            .output()?;
        if !removed.status.success() {
            return Err(format!(
                "failed to remove owned PostgreSQL: {}",
                String::from_utf8_lossy(&removed.stderr)
            )
            .into());
        }
        let absent = Command::new("docker")
            .args(["inspect", &self.container_id])
            .output()?;
        if absent.status.success() {
            return Err("owned PostgreSQL remains after cleanup".into());
        }
        self.cleaned = true;
        Ok(())
    }

    fn has_exact_owned_identity(&self) -> bool {
        Command::new("docker")
            .args([
                "inspect",
                "--format",
                "{{.Id}} {{ index .Config.Labels \"graphql-orm.test-owner\" }}",
                &self.container_id,
            ])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .is_some_and(|output| {
                String::from_utf8_lossy(&output.stdout).trim()
                    == format!("{} {}", self.container_id, self.owner_token)
            })
    }
}

impl Drop for OwnedPostgres {
    fn drop(&mut self) {
        if !self.cleaned && self.has_exact_owned_identity() {
            let _ = Command::new("docker")
                .args(["rm", "--force", "--volumes", &self.container_id])
                .output();
        }
    }
}
