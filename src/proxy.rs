use crate::config::ProxyConfig;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Request, Response};
use hyper::body::Incoming;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

#[derive(Clone, Debug)]
pub struct Backend {
    pub address: String,
    pub healthy: bool,
}

pub struct Balancer {
    backends: Arc<RwLock<Vec<Backend>>>,
    counter: AtomicUsize,
    strategy: BalancerStrategy,
}

#[derive(Clone, Copy, PartialEq)]
enum BalancerStrategy {
    RoundRobin,
    Random,
}

impl Balancer {
    pub fn new(addresses: &[String], strategy: &str) -> Self {
        let backends: Vec<Backend> = addresses.iter()
            .map(|addr| Backend {
                address: addr.clone(),
                healthy: true,
            })
            .collect();

        let strat = match strategy {
            "random" => BalancerStrategy::Random,
            _ => BalancerStrategy::RoundRobin,
        };

        Self {
            backends: Arc::new(RwLock::new(backends)),
            counter: AtomicUsize::new(0),
            strategy: strat,
        }
    }

    pub async fn pick(&self) -> Option<String> {
        let backends = self.backends.read().await;
        let healthy: Vec<&Backend> = backends.iter().filter(|b| b.healthy).collect();

        if healthy.is_empty() {
            return None;
        }

        match self.strategy {
            BalancerStrategy::RoundRobin => {
                let idx = self.counter.fetch_add(1, Ordering::Relaxed) % healthy.len();
                Some(healthy[idx].address.clone())
            }
            BalancerStrategy::Random => {
                use rand::Rng;
                let idx = rand::thread_rng().gen_range(0..healthy.len());
                Some(healthy[idx].address.clone())
            }
        }
    }

    pub async fn set_health(&self, address: &str, healthy: bool) {
        let mut backends = self.backends.write().await;
        for backend in backends.iter_mut() {
            if backend.address == address {
                backend.healthy = healthy;
                break;
            }
        }
    }

    pub async fn start_health_checks(
        self: Arc<Self>,
        health_path: Option<String>,
        interval_secs: u64,
        timeout_secs: u64,
    ) {
        let health_path = health_path.unwrap_or_else(|| "/".to_string());
        let interval = Duration::from_secs(interval_secs);
        let timeout = Duration::from_secs(timeout_secs);
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .unwrap();

        loop {
            tokio::time::sleep(interval).await;

            let backends = self.backends.read().await;
            let addresses: Vec<String> = backends.iter().map(|b| b.address.clone()).collect();
            drop(backends);

            for addr in &addresses {
                let url = format!("{}{}", addr.trim_end_matches('/'), health_path);
                let healthy = client.get(&url).send().await
                    .map(|res| res.status().is_success())
                    .unwrap_or(false);

                self.set_health(addr, healthy).await;

                if !healthy {
                    tracing::warn!("Health check failed for {}", addr);
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct ProxyTarget {
    pub path: String,
    pub balancer: Arc<Balancer>,
}

impl ProxyTarget {
    pub fn from_config(config: &ProxyConfig) -> Self {
        let balancer = Arc::new(Balancer::new(&config.upstreams, &config.balancer));

        let balancer_clone = balancer.clone();
        let health_path = config.health_path.clone();
        let interval = config.health_interval;
        let timeout = config.health_timeout;

        if config.health_path.is_some() {
            tokio::spawn(async move {
                balancer_clone.start_health_checks(health_path, interval, timeout).await;
            });
        }

        Self {
            path: config.path.clone(),
            balancer,
        }
    }
}

pub async fn handle_proxy(
    req: Request<Incoming>,
    target: &ProxyTarget,
) -> anyhow::Result<Response<Full<Bytes>>> {
    let upstream = target.balancer.pick().await
        .ok_or_else(|| anyhow::anyhow!("No healthy upstreams available"))?;

    let path_and_query = req.uri().path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let url = format!("{}{}", upstream.trim_end_matches('/'), path_and_query);

    let method = req.method().clone();
    let headers = req.headers().clone();
    let body_bytes = req.collect()
        .await
        .map(|c| c.to_bytes())
        .unwrap_or_default();

    let client = reqwest::Client::new();
    let proxy_req = client
        .request(method, &url)
        .body(reqwest::Body::from(body_bytes.to_vec()))
        .headers(headers);

    let proxy_resp = proxy_req.send().await?;

    let status = proxy_resp.status();
    let resp_headers = proxy_resp.headers().clone();
    let resp_body = proxy_resp.bytes().await?;

    let mut builder = Response::builder().status(status);
    if let Some(headers) = builder.headers_mut() {
        for (key, value) in resp_headers.iter() {
            let key_str = key.as_str().to_lowercase();
            if key_str == "transfer-encoding" || key_str == "connection" {
                continue;
            }
            headers.insert(key, value.clone());
        }
    }

    let resp = builder
        .body(Full::new(resp_body))
        .map_err(|e| anyhow::anyhow!("Failed to build response: {}", e))?;

    Ok(resp)
}
