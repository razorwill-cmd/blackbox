//! The recording proxy, history API and dashboard on one loopback port, as
//! `blackbox start` and `blackbox run` both serve them.
use std::{future::IntoFuture as _, net::SocketAddr, path::Path, time::Duration};

use anyhow::{Context, Result};
use blackbox_core::{Branch, Session};
use blackbox_proxy::ApiToken;
use tokio::{sync::oneshot, task::JoinHandle};

use crate::{assets, config, config_api};

pub struct Serving {
    pub address: SocketAddr,
    pub session: Session,
    pub branch: Branch,
    pub token: ApiToken,
    pub settings: config::Settings,
    proxy: blackbox_proxy::RecordingProxy,
    stop: oneshot::Sender<()>,
    server: JoinHandle<std::io::Result<()>>,
}

/// Bind `port` (0 for any free port), open the store and start serving into
/// a new session named `name`.
pub async fn serve(
    project: &Path,
    flags: config::Flags,
    settings: config::Settings,
    port: u16,
    name: &str,
) -> Result<Serving> {
    let proxy = blackbox_proxy::RecordingProxy::new(blackbox_proxy::Upstreams {
        openai: &settings.upstreams.openai,
        anthropic: &settings.upstreams.anthropic,
        llama: &settings.upstreams.llama,
    })?
    .with_memory_budget(settings.memory_budget_mib << 20);
    let proxy = match settings.storage_quota_mib {
        Some(mib) => proxy.with_storage_quota(mib << 20),
        None => proxy,
    };
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .with_context(|| format!("could not listen on 127.0.0.1:{port}"))?;
    let address = listener.local_addr()?;
    let proxy = proxy.with_listen_address(address);
    let proxy = match std::env::current_exe() {
        Ok(path) => proxy.with_executable(path.display().to_string()),
        Err(_) => proxy,
    };
    let proxy = if settings.redact {
        proxy
    } else {
        tracing::warn!("credential masking is off; bodies are stored exactly as sent");
        proxy.without_redaction()
    };
    let store = blackbox_store::Store::open(project).await?;
    let token =
        ApiToken::load_or_create(project).context("could not read or create the API token")?;
    let (session, branch) = store.find_or_create_session(name).await?;
    let app = proxy
        .router(store.clone(), &branch, token.clone())
        .merge(config_api::routes(
            config_api::ConfigState {
                project: project.to_path_buf(),
                flags,
                running: settings.clone(),
                store,
                session_id: session.id,
                lock: Default::default(),
            },
            token.clone(),
        ))
        .fallback(axum::routing::get(assets::serve));
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .into_future(),
    );
    Ok(Serving {
        address,
        session,
        branch,
        token,
        settings,
        proxy,
        stop,
        server,
    })
}

impl Serving {
    pub fn dashboard(&self) -> String {
        format!("http://{}/auth?token={}", self.address, self.token.as_str())
    }

    /// Stop accepting requests, give open ones `grace` to finish, then
    /// flush the recording.
    pub async fn shutdown(self, grace: Duration) -> Result<()> {
        let _ = self.stop.send(());
        let mut server = self.server;
        let result = match tokio::time::timeout(grace, &mut server).await {
            Ok(joined) => joined
                .map_err(anyhow::Error::from)
                .and_then(|served| Ok(served?)),
            Err(_) => {
                // A dashboard's live feed can hold its connection open.
                server.abort();
                Ok(())
            }
        };
        self.proxy.finish().await;
        result
    }

    /// Serve until the server fails or Ctrl+C.
    pub async fn until_interrupted(mut self) -> Result<()> {
        let failed = tokio::select! {
            _ = tokio::signal::ctrl_c() => None,
            joined = &mut self.server => Some(joined),
        };
        match failed {
            None => self.shutdown(Duration::from_secs(5)).await,
            Some(joined) => {
                self.proxy.finish().await;
                Ok(joined??)
            }
        }
    }
}
