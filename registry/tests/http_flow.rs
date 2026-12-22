#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::future::IntoFuture;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use registry::acme_dns::AcmeDnsClient;
use registry::actor::{self, bootstrap};
use registry::config::{Config, Paths};
use registry::http::{self, AppState, Provisioning};
use registry::poll;
use registry::traefik::TraefikClient;
use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};

const USER: &str = "user-1";
const PASS: &str = "pw-secret";
const SUB: &str = "sub-1";
const TXT: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const UNREACHABLE_ACME: &str = "http://127.0.0.1:1";

const ROUTERS: &str = r#"[
  {"name":"svc@docker","rule":"Host(`svc.a.com`) || Host(`evil.b.org`)","status":"enabled","service":"svc"},
  {"name":"off@docker","rule":"Host(`off.a.com`)","status":"disabled"}
]"#;

const REGISTER_BODY: &str = r#"{"username":"user-1","password":"pw-secret","subdomain":"sub-1","fulldomain":"sub-1.auth.lab.lan","allowfrom":[]}"#;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn json(body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

async fn routers(State(fail): State<Arc<AtomicBool>>) -> Response {
    if fail.load(Ordering::SeqCst) {
        return (StatusCode::INTERNAL_SERVER_ERROR, "down").into_response();
    }
    json(ROUTERS)
}

#[derive(Clone)]
struct AcmeMock {
    registers: Arc<AtomicUsize>,
    gate: Option<Arc<Notify>>,
}

async fn acme_register(State(mock): State<AcmeMock>) -> Response {
    mock.registers.fetch_add(1, Ordering::SeqCst);
    if let Some(gate) = &mock.gate {
        gate.notified().await;
    }
    json(REGISTER_BODY)
}

async fn acme_update(headers: HeaderMap, body: Bytes) -> Response {
    let user = headers.get("x-api-user").and_then(|v| v.to_str().ok());
    let key = headers.get("x-api-key").and_then(|v| v.to_str().ok());
    if user == Some(USER) && key.is_some() {
        let text = String::from_utf8_lossy(&body).into_owned();
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            text,
        )
            .into_response();
    }
    StatusCode::UNAUTHORIZED.into_response()
}

async fn serve(app: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(axum::serve(listener, app).into_future());
    addr
}

struct Harness {
    base: String,
    client: reqwest::Client,
    dir: PathBuf,
    zone_file: PathBuf,
    state_file: PathBuf,
    traefik_fail: Arc<AtomicBool>,
    registers: Arc<AtomicUsize>,
    _shutdown: watch::Sender<bool>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Harness {
    /// Starts a mock Traefik (endpoint of zone a.com on 127.0.0.1), an optional mock acme-dns
    /// and the registry stack. `acme` is the acme-dns upstream URL the registry uses.
    async fn start(use_mock_acme: bool, max_failures: u32) -> Self {
        Self::start_with_gate(use_mock_acme, max_failures, None).await
    }

    /// Like `start`, with mock acme-dns registrations that wait for `gate` before answering.
    async fn start_with_gate(
        use_mock_acme: bool,
        max_failures: u32,
        gate: Option<Arc<Notify>>,
    ) -> Self {
        let traefik_fail = Arc::new(AtomicBool::new(false));
        let traefik_addr = serve(
            Router::new()
                .route("/api/http/routers", get(routers))
                .with_state(traefik_fail.clone()),
        )
        .await;
        let registers = Arc::new(AtomicUsize::new(0));
        let acme_upstream = if use_mock_acme {
            let addr = serve(
                Router::new()
                    .route("/register", post(acme_register))
                    .route("/update", post(acme_update))
                    .with_state(AcmeMock {
                        registers: registers.clone(),
                        gate,
                    }),
            )
            .await;
            format!("http://{addr}")
        } else {
            UNREACHABLE_ACME.to_owned()
        };

        let dir = std::env::temp_dir().join(format!(
            "dns-reg-e2e-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");

        let mut config = Config::from_lookup(|key| match key {
            "DOMAIN" => Some("lab.lan".to_owned()),
            "HOST_IP" => Some("10.9.8.7".to_owned()),
            "DOMAINS" => Some(format!("a.com=127.0.0.1:{}", traefik_addr.port())),
            "ACME_DNS_UPSTREAM" => Some(acme_upstream.clone()),
            _ => None,
        })
        .expect("config");
        config.poll_interval = Duration::from_millis(100);
        config.max_failures = NonZeroU32::new(max_failures).expect("nonzero");
        config.paths = Paths {
            state_file: dir.join("state.json"),
            zone_dir: dir.join("zones"),
            corefile_fragment: dir.join("zones.conf"),
        };
        let zone_file = config.paths.zone_dir.join("db.a.com");
        let state_file = config.paths.state_file.clone();
        let config = Arc::new(config);

        let registry = bootstrap(config.clone()).await.expect("bootstrap");
        let (shutdown, shutdown_rx) = watch::channel(false);
        let (handle, actor_task) = actor::spawn(registry, shutdown_rx.clone());
        tokio::spawn(actor_task);
        for zone in &config.zones {
            for endpoint in &zone.endpoints {
                tokio::spawn(poll::run_endpoint(
                    handle.clone(),
                    TraefikClient::new().expect("client"),
                    zone.zone.clone(),
                    *endpoint,
                    config.poll_interval,
                    shutdown_rx.clone(),
                ));
            }
        }
        let app = http::router(AppState {
            handle,
            acme: AcmeDnsClient::new(&config.acme_dns_upstream).expect("acme client"),
            provisioning: Provisioning::default(),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let registry_addr = listener.local_addr().expect("addr");
        tokio::spawn(
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .into_future(),
        );

        Self {
            base: format!("http://{registry_addr}"),
            client: reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("client"),
            dir,
            zone_file,
            state_file,
            traefik_fail,
            registers,
            _shutdown: shutdown,
        }
    }

    async fn get(&self, path: &str) -> (StatusCode, String) {
        let response = self
            .client
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .expect("request");
        let status = response.status();
        (status, response.text().await.expect("body"))
    }

    async fn update(&self, user: &str, key: &str, subdomain: &str) -> StatusCode {
        self.client
            .post(format!("{}/update", self.base))
            .header("X-Api-User", user)
            .header("X-Api-Key", key)
            .header("Content-Type", "application/json")
            .body(format!(r#"{{"subdomain":"{subdomain}","txt":"{TXT}"}}"#))
            .send()
            .await
            .expect("request")
            .status()
    }

    async fn health(&self) -> serde_json::Value {
        let (_, body) = self.get("/healthz").await;
        serde_json::from_str(&body).expect("json")
    }

    /// Waits, with a bound, until the first endpoint reports `hosts` published hosts.
    async fn wait_published(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.health().await["endpoints"][0]["hosts"] != 1 {
            assert!(Instant::now() < deadline, "host never published");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn wait_withdrawn(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.health().await["endpoints"][0]["state"] != "removed" {
            assert!(Instant::now() < deadline, "endpoint never removed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn zone_text(&self) -> String {
        std::fs::read_to_string(&self.zone_file).unwrap_or_default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn storage_and_update_flow() {
    let h = Harness::start(true, 3).await;
    h.wait_published().await;

    let (status, body) = h.get("/acme/svc.a.com").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let account: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(account["username"], USER);
    assert_eq!(account["password"], PASS);
    assert_eq!(account["fulldomain"], "sub-1.auth.lab.lan");

    assert_eq!(h.get("/acme/svc.a.com").await.0, StatusCode::OK);
    assert_eq!(
        h.registers.load(Ordering::SeqCst),
        1,
        "account must be reused"
    );

    let zone = h.zone_text();
    assert!(zone.contains("_acme-challenge.svc.a.com. 300 IN CNAME sub-1.auth.lab.lan."));
    assert!(zone.contains("svc.a.com. 300 IN A 127.0.0.1"));

    assert_eq!(h.update(USER, PASS, SUB).await, StatusCode::OK);
    assert_eq!(h.update(USER, PASS, "other").await, StatusCode::FORBIDDEN);
    assert_eq!(h.update(USER, "wrong", SUB).await, StatusCode::FORBIDDEN);
    assert_eq!(h.update("unknown", PASS, SUB).await, StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread")]
async fn unpublished_and_foreign_hosts_are_refused() {
    let h = Harness::start(false, 3).await;
    h.wait_published().await;
    assert_eq!(h.get("/acme/other.a.com").await.0, StatusCode::FORBIDDEN);
    assert_eq!(h.get("/acme/off.a.com").await.0, StatusCode::FORBIDDEN);
    assert_eq!(h.get("/acme/evil.b.org").await.0, StatusCode::FORBIDDEN);
    assert_eq!(h.get("/acme/*.a.com").await.0, StatusCode::BAD_REQUEST);
    let post = h
        .client
        .post(format!("{}/acme/svc.a.com", h.base))
        .send()
        .await
        .expect("request");
    assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(h.get("/register").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn acme_dns_unreachable_returns_503() {
    let h = Harness::start(false, 3).await;
    h.wait_published().await;
    assert_eq!(
        h.get("/acme/svc.a.com").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn persistence_failure_returns_500_and_no_account() {
    let h = Harness::start(true, 3).await;
    h.wait_published().await;
    std::fs::remove_file(&h.state_file).expect("remove state");
    std::fs::create_dir(&h.state_file).expect("block state path");

    let (status, body) = h.get("/acme/svc.a.com").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!body.contains(PASS), "password leaked");
    assert_eq!(
        h.get("/acme/svc.a.com").await.0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert!(!h.zone_text().contains("_acme-challenge"));
}

#[tokio::test(flavor = "multi_thread")]
async fn unreachable_endpoint_is_withdrawn_after_max_failures() {
    let h = Harness::start(false, 2).await;
    h.wait_published().await;
    h.traefik_fail.store(true, Ordering::SeqCst);
    h.wait_withdrawn().await;
    assert!(!h.zone_text().contains("svc.a.com. 300 IN A"));
    assert_eq!(h.get("/acme/svc.a.com").await.0, StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_first_requests_register_once() {
    let gate = Arc::new(Notify::new());
    let h = Harness::start_with_gate(true, 3, Some(gate.clone())).await;
    h.wait_published().await;

    let url = format!("{}/acme/svc.a.com", h.base);
    let client = h.client.clone();
    let first =
        tokio::spawn(async move { client.get(url).send().await.expect("request").status() });
    let deadline = Instant::now() + Duration::from_secs(10);
    while h.registers.load(Ordering::SeqCst) == 0 {
        assert!(
            Instant::now() < deadline,
            "first registration never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let second = tokio::time::timeout(Duration::from_secs(5), h.get("/acme/svc.a.com"))
        .await
        .expect("second request must not wait for the first registration");
    assert_eq!(second.0, StatusCode::SERVICE_UNAVAILABLE);

    gate.notify_one();
    assert_eq!(first.await.expect("join"), StatusCode::OK);
    assert_eq!(
        h.registers.load(Ordering::SeqCst),
        1,
        "one acme-dns account"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn host_too_long_for_challenge_name_is_refused_before_provisioning() {
    let h = Harness::start(true, 3).await;
    h.wait_published().await;
    let host = [
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(46),
    ]
    .join(".");
    let (status, _) = h.get(&format!("/acme/{host}")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(h.registers.load(Ordering::SeqCst), 0);
}
