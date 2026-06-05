use crate::config::Config;
use crate::handler::{self, Router, StaticRoute};
use crate::proxy::ProxyTarget;
use crate::tls::{self, ChallengeStore, CertificateSource};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::sync::Arc;
use tokio::net::TcpListener;

pub async fn run(config: Config) -> anyhow::Result<()> {
    let challenge_store = ChallengeStore::new();

    let (tls_acceptor, cert_source) = tls::setup_tls(&config.tls, &challenge_store).await?;

    let redirect_https = matches!(cert_source, CertificateSource::Acme | CertificateSource::Custom);

    let router = build_router(&config, challenge_store, redirect_https);

    let http_addr = format!("{}:{}", config.host, config.http_port);
    let https_addr = format!("{}:{}", config.host, config.port);

    let http_listener = TcpListener::bind(&http_addr).await
        .map_err(|e| anyhow::anyhow!("Failed to bind HTTP {}: {}", http_addr, e))?;
    tracing::info!("HTTP server listening on {}", http_addr);

    let https_listener = TcpListener::bind(&https_addr).await
        .map_err(|e| anyhow::anyhow!("Failed to bind HTTPS {}: {}", https_addr, e))?;
    tracing::info!("HTTPS server listening on {}", https_addr);

    let router_http = router.clone();
    let http_handle = tokio::spawn(async move {
        loop {
            match http_listener.accept().await {
                Ok((stream, peer)) => {
                    let router = router_http.clone();
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req| {
                            let r = router.clone();
                            async move { handler::handle_request(req, r).await }
                        });
                        if let Err(e) = http1::Builder::new()
                            .serve_connection(io, svc)
                            .await
                        {
                            tracing::debug!("HTTP connection error from {}: {}", peer, e);
                        }
                    });
                }
                Err(e) => tracing::error!("HTTP accept error: {}", e),
            }
        }
    });

    let router_https = router.clone();
    let https_handle = tokio::spawn(async move {
        loop {
            match https_listener.accept().await {
                Ok((stream, peer)) => {
                    let router = router_https.clone();
                    let acceptor = tls_acceptor.clone();
                    tokio::spawn(async move {
                        let tls_stream = match acceptor.accept(stream).await {
                            Ok(s) => s,
                            Err(e) => {
                                tracing::debug!("TLS handshake failed for {}: {}", peer, e);
                                return;
                            }
                        };
                        let io = TokioIo::new(tls_stream);
                        let svc = service_fn(move |req| {
                            let r = router.clone();
                            async move { handler::handle_request(req, r).await }
                        });
                        if let Err(e) = http1::Builder::new()
                            .serve_connection(io, svc)
                            .await
                        {
                            tracing::debug!("HTTPS connection error from {}: {}", peer, e);
                        }
                    });
                }
                Err(e) => tracing::error!("HTTPS accept error: {}", e),
            }
        }
    });

    tokio::select! {
        _ = http_handle => tracing::warn!("HTTP server stopped"),
        _ = https_handle => tracing::warn!("HTTPS server stopped"),
    }

    Ok(())
}

fn build_router(
    config: &Config,
    challenge_store: ChallengeStore,
    redirect_https: bool,
) -> Arc<Router> {
    let static_routes: Vec<StaticRoute> = config.static_.iter()
        .map(|s| StaticRoute {
            prefix: s.path.clone(),
            root: s.root.clone(),
            index: s.index.clone(),
        })
        .collect();

    let proxy_targets: Vec<ProxyTarget> = config.proxy.iter()
        .map(ProxyTarget::from_config)
        .collect();

    Arc::new(Router {
        static_routes,
        proxy_routes: proxy_targets,
        challenge_store,
        redirect_https,
    })
}
