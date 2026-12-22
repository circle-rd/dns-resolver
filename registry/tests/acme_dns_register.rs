#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::future::IntoFuture;

use axum::Router;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::post;
use registry::acme_dns::AcmeDnsClient;
use registry::error::RegistryError;
use tokio::net::TcpListener;

async fn mock_acme_dns(body: &'static str) -> reqwest::Url {
    let app = Router::new().route(
        "/register",
        post(move || async move {
            ([(header::CONTENT_TYPE, "application/json")], body).into_response()
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(axum::serve(listener, app).into_future());
    reqwest::Url::parse(&format!("http://{addr}")).expect("url")
}

async fn register(body: &'static str) -> Result<(), RegistryError> {
    let upstream = mock_acme_dns(body).await;
    let client = AcmeDnsClient::new(&upstream).expect("client");
    client.register().await.map(|_| ())
}

#[tokio::test(flavor = "multi_thread")]
async fn complete_response_is_accepted() {
    let body = r#"{"username":"user-1","password":"pw","subdomain":"sub-1","fulldomain":"sub-1.auth.lab.lan"}"#;
    assert!(register(body).await.is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_password_is_refused() {
    let body = r#"{"username":"user-1","password":"","subdomain":"sub-1","fulldomain":"sub-1.auth.lab.lan"}"#;
    let err = register(body).await.expect_err("refused");
    assert!(matches!(err, RegistryError::Upstream { .. }));
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_fulldomain_is_an_upstream_error() {
    let body = r#"{"username":"user-1","password":"pw","subdomain":"sub-1","fulldomain":"bad_name.lab.lan"}"#;
    let err = register(body).await.expect_err("refused");
    assert!(matches!(err, RegistryError::Upstream { .. }));
}
