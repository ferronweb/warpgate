use crate::tls::ChallengeStore;
use bytes::Bytes;
use http_body_util::Full;
use hyper::{Request, Response, Method, StatusCode};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct Router {
    pub static_routes: Vec<StaticRoute>,
    pub proxy_routes: Vec<crate::proxy::ProxyTarget>,
    pub challenge_store: ChallengeStore,
    pub redirect_https: bool,
}

pub struct StaticRoute {
    pub prefix: String,
    pub root: PathBuf,
    pub index: Vec<String>,
}

fn build_error_response(status: StatusCode, message: &str) -> Response<Full<Bytes>> {
    let body = format!("<!DOCTYPE html><html><head><title>{}</title></head><body><h1>{}</h1><p>{}</p></body></html>",
        status.as_u16(), status.canonical_reason().unwrap_or("Error"), message);
    Response::builder()
        .status(status)
        .header("Content-Type", "text/html; charset=utf-8")
        .header("Content-Length", body.len().to_string())
        .body(Full::new(Bytes::from(body)))
        .unwrap()
}

fn build_redirect(url: &str) -> Response<Full<Bytes>> {
    Response::builder()
        .status(StatusCode::FOUND)
        .header("Location", url)
        .body(Full::new(Bytes::new()))
        .unwrap()
}

pub async fn handle_acme_challenge(
    token: &str,
    challenge_store: &ChallengeStore,
) -> Option<Response<Full<Bytes>>> {
    let proof = challenge_store.get(token)?;
    Some(
        Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", "application/octet-stream")
            .header("Content-Length", proof.len().to_string())
            .body(Full::new(Bytes::from(proof)))
            .unwrap()
    )
}

fn sanitize_path(base: &Path, requested: &str) -> Option<PathBuf> {
    let requested = requested.trim_start_matches('/');
    let full_path = base.join(requested);

    let canonical = full_path.canonicalize().ok()?;
    let base_canonical = base.canonicalize().ok()?;

    if canonical.starts_with(&base_canonical) && (canonical.is_file() || canonical.is_dir()) {
        Some(canonical)
    } else {
        None
    }
}

async fn serve_file(path: &Path) -> Result<Response<Full<Bytes>>, StatusCode> {
    let content = tokio::fs::read(path).await.map_err(|_| StatusCode::NOT_FOUND)?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();

    Ok(
        Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", mime.as_ref())
            .header("Content-Length", content.len().to_string())
            .body(Full::new(Bytes::from(content)))
            .unwrap()
    )
}

pub async fn handle_static(
    req_uri: &str,
    route: &StaticRoute,
) -> Result<Response<Full<Bytes>>, StatusCode> {
    let relative = req_uri.trim_start_matches(&route.prefix);
    let relative = if relative.is_empty() { "/" } else { relative };

    let path = sanitize_path(&route.root, relative).ok_or(StatusCode::NOT_FOUND)?;

    if path.is_dir() {
        for index_name in &route.index {
            let index_path = path.join(index_name);
            if index_path.is_file() {
                return serve_file(&index_path).await;
            }
        }
        return Err(StatusCode::NOT_FOUND);
    }

    serve_file(&path).await
}

pub async fn handle_request(
    req: Request<hyper::body::Incoming>,
    state: Arc<Router>,
) -> Result<Response<Full<Bytes>>, std::convert::Infallible> {
    let uri_path = req.uri().path().to_string();
    let method = req.method().clone();

    if method == Method::CONNECT {
        return Ok(build_error_response(StatusCode::BAD_REQUEST, "CONNECT not supported"));
    }

    if state.redirect_https && method != Method::CONNECT {
        let host = req.headers()
            .get("Host")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("localhost");
        let https_url = format!("https://{}{}", host, uri_path);
        return Ok(build_redirect(&https_url));
    }

    if uri_path.starts_with("/.well-known/acme-challenge/") {
        let token = uri_path.trim_start_matches("/.well-known/acme-challenge/");
        if let Some(resp) = handle_acme_challenge(token, &state.challenge_store).await {
            return Ok(resp);
        }
    }

    for route in &state.static_routes {
        if uri_path.starts_with(&route.prefix) {
            match handle_static(&uri_path, route).await {
                Ok(resp) => return Ok(resp),
                Err(StatusCode::NOT_FOUND) => continue,
                Err(_) => return Ok(build_error_response(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")),
            }
        }
    }

    for target in &state.proxy_routes {
        if uri_path.starts_with(&target.path) {
            match crate::proxy::handle_proxy(req, target).await {
                Ok(resp) => return Ok(resp),
                Err(e) => {
                    tracing::error!("Proxy error: {}", e);
                    return Ok(build_error_response(StatusCode::BAD_GATEWAY, "Bad Gateway"));
                }
            }
        }
    }

    Ok(build_error_response(StatusCode::NOT_FOUND, "Not Found"))
}
