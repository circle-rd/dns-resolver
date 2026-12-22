#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::future::IntoFuture;

use axum::Router;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::post;
use registry::acme_dns::AcmeDnsClient;
use registry::error::RegistryError;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

struct MockServer {
    upstream: reqwest::Url,
    task: JoinHandle<()>,
}

impl MockServer {
    async fn start(body: &'static str) -> Self {
        let app = Router::new().route(
            "/register",
            post(move || async move {
                ([(header::CONTENT_TYPE, "application/json")], body).into_response()
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).into_future().await;
        });
        Self {
            upstream: reqwest::Url::parse(&format!("http://{addr}")).expect("url"),
            task,
        }
    }

    async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

async fn register(body: &'static str) -> Result<(), RegistryError> {
    let server = MockServer::start(body).await;
    let client = AcmeDnsClient::new(&server.upstream).expect("client");
    let result = client.register().await.map(|_| ());
    server.stop().await;
    result
}

#[tokio::test]
async fn complete_response_is_accepted() {
    let body = r#"{"username":"user-1","password":"pw","subdomain":"sub-1","fulldomain":"sub-1.auth.lab.lan"}"#;
    assert!(register(body).await.is_ok());
}

#[tokio::test]
async fn empty_password_is_refused() {
    let body = r#"{"username":"user-1","password":"","subdomain":"sub-1","fulldomain":"sub-1.auth.lab.lan"}"#;
    let err = register(body).await.expect_err("refused");
    assert!(matches!(err, RegistryError::Upstream { .. }));
}

#[tokio::test]
async fn invalid_fulldomain_is_an_upstream_error() {
    let body = r#"{"username":"user-1","password":"pw","subdomain":"sub-1","fulldomain":"bad_name.lab.lan"}"#;
    let err = register(body).await.expect_err("refused");
    assert!(matches!(err, RegistryError::Upstream { .. }));
}
