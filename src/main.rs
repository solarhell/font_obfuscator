mod assemble;
mod config;
mod core;
mod harden;
mod model;
mod outline;
mod utils;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Serialize;
use tokio::sync::Semaphore;
use tower_http::cors::CorsLayer;

use crate::config::AppConfig;
use crate::core::{ObfuscateError, Options};
use crate::model::{
    EncryptPlusRequest, EncryptPlusResponse, EncryptRequest, EncryptResponse, base64ed,
    error_response, success_response,
};

struct AppState {
    config: AppConfig,
    font_data: Arc<[u8]>,
    /// Font generation is CPU-bound; this bounds how many run at once.
    jobs: Arc<Semaphore>,
}

impl AppState {
    fn new(config: AppConfig, font_data: Vec<u8>) -> Self {
        Self {
            jobs: Arc::new(Semaphore::new(config.max_concurrency)),
            font_data: font_data.into(),
            config,
        }
    }

    fn options(&self, only_ttf: bool, harden: bool) -> Options {
        Options {
            only_ttf,
            harden,
            max_chars: self.config.max_chars,
        }
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();

    let config = AppConfig::from_env();
    let font_data = load_base_font(&config.base_font_path);
    if let Err(e) = core::validate_base_font(&font_data) {
        tracing::error!("基础字体 '{}' 不可用: {e}", config.base_font_path);
        std::process::exit(1);
    }
    let addr = format!("{}:{}", config.listen_addr, config.port);
    let state = Arc::new(AppState::new(config, font_data));

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .unwrap_or_else(|e| panic!("无法监听 {addr}: {e}"));
    tracing::info!("服务启动于 {}", addr);
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("服务异常退出");
}

/// Reads the base font, falling back to a path relative to the executable.
fn load_base_font(path: &str) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
            .unwrap_or_default();
        std::fs::read(exe_dir.join(path))
            .unwrap_or_else(|_| panic!("无法读取基础字体文件 '{path}': {e}"))
    })
}

/// Resolves on Ctrl-C or SIGTERM so in-flight requests can finish.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
    tracing::info!("正在关闭服务");
}

fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/encrypt", post(encrypt))
        .route("/api/encrypt-plus", post(encrypt_plus))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn index() -> &'static str {
    "it works"
}

/// Runs a font job on the blocking pool, bounded by the job semaphore.
///
/// The permit moves into the blocking task: if the client disconnects, the
/// request future is dropped but the job keeps running, and it must keep
/// counting against the limit until it finishes.
///
/// Invalid requests are answered with HTTP 200 and `message: "error"`, as the
/// API always has. Server-side failures (base font, font generation, panics)
/// are logged and answered with HTTP 500.
async fn run_job<T, F>(state: &AppState, job: F) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce() -> Result<T, ObfuscateError> + Send + 'static,
{
    let Ok(permit) = Arc::clone(&state.jobs).acquire_owned().await else {
        return internal_error();
    };
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        job()
    });
    match task.await {
        Ok(result) => job_response(result),
        Err(e) => {
            tracing::error!("字体生成任务失败: {e}");
            internal_error()
        }
    }
}

fn job_response<T: Serialize>(result: Result<T, ObfuscateError>) -> Response {
    match result {
        Ok(data) => Json(success_response(data)).into_response(),
        Err(e) if e.is_client_error() => Json(error_response::<()>(&e.to_string())).into_response(),
        Err(e) => {
            tracing::error!("字体生成失败: {e}");
            internal_error()
        }
    }
}

fn internal_error() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(error_response::<()>("内部错误")),
    )
        .into_response()
}

async fn encrypt(State(state): State<Arc<AppState>>, Json(req): Json<EncryptRequest>) -> Response {
    let options = state.options(req.only_ttf, req.harden);
    let font = Arc::clone(&state.font_data);
    let names = state.config.font.clone();
    run_job(&state, move || {
        let mut rng = rand::rng();
        let files = if req.keep_all {
            core::obfuscate_full(&req.plaintext, &req.shadowtext, &font, &options, &mut rng)
        } else {
            core::obfuscate(
                &req.plaintext,
                &req.shadowtext,
                &font,
                &names,
                &options,
                &mut rng,
            )
        }?;
        Ok(EncryptResponse {
            base64ed: base64ed(&files),
        })
    })
    .await
}

async fn encrypt_plus(
    State(state): State<Arc<AppState>>,
    Json(req): Json<EncryptPlusRequest>,
) -> Response {
    let options = state.options(req.only_ttf, req.harden);
    let font = Arc::clone(&state.font_data);
    let names = state.config.font.clone();
    run_job(&state, move || {
        let out = core::obfuscate_plus(&req.plaintext, &font, &names, &options, &mut rand::rng())?;
        Ok(EncryptPlusResponse {
            base64ed: base64ed(&out.files),
            html_entities: out.html_entities,
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use http_body_util::BodyExt;
    use skrifa::raw::{FontRef, TableProvider};
    use tower::ServiceExt;

    fn app() -> Router {
        let config = AppConfig {
            max_chars: 10,
            max_concurrency: 2,
            ..AppConfig::default()
        };
        let font = std::fs::read(&config.base_font_path).unwrap();
        router(Arc::new(AppState::new(config, font)))
    }

    async fn post_json(path: &str, body: &str) -> (StatusCode, serde_json::Value) {
        let resp = app()
            .oneshot(
                Request::post(path)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn decode(v: &serde_json::Value) -> Vec<u8> {
        STANDARD.decode(v.as_str().unwrap()).unwrap()
    }

    fn family_name(ttf: &[u8]) -> String {
        let font = FontRef::new(ttf).unwrap();
        let name = font.name().unwrap();
        name.name_record()
            .iter()
            .find(|r| r.name_id().to_u16() == 1)
            .map(|r| r.string(name.string_data()).unwrap().to_string())
            .unwrap()
    }

    #[tokio::test]
    async fn index_works() {
        let resp = app()
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], b"it works");
    }

    #[tokio::test]
    async fn encrypt_returns_ttf_and_woff2() {
        let (status, body) = post_json(
            "/api/encrypt",
            r#"{"plaintext":"真好","shadowtext":"假的","only_ttf":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["message"], "success");
        let ttf = decode(&body["response"]["base64ed"]["ttf"]);
        assert!(FontRef::new(&ttf).is_ok());
        assert_eq!(
            &decode(&body["response"]["base64ed"]["woff2"])[..4],
            b"wOF2"
        );
    }

    #[tokio::test]
    async fn encrypt_hardens_by_default() {
        let req = r#"{"plaintext":"真","shadowtext":"假","only_ttf":true}"#;
        let (_, body) = post_json("/api/encrypt", req).await;
        let name = family_name(&decode(&body["response"]["base64ed"]["ttf"]));
        assert_ne!(name, "MyAwesomeFont");

        let req = r#"{"plaintext":"真","shadowtext":"假","only_ttf":true,"harden":false}"#;
        let (_, body) = post_json("/api/encrypt", req).await;
        let name = family_name(&decode(&body["response"]["base64ed"]["ttf"]));
        assert_eq!(name, "MyAwesomeFont");
    }

    #[tokio::test]
    async fn encrypt_reports_validation_errors_in_body() {
        let (status, body) = post_json(
            "/api/encrypt",
            r#"{"plaintext":"a b","shadowtext":"cde","only_ttf":true}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["message"], "error");
        assert_eq!(body["hint"], "明文或阴书不允许含有空格");
        assert!(body["response"].is_null());
    }

    #[tokio::test]
    async fn encrypt_plus_enforces_char_limit() {
        let (_, body) = post_json(
            "/api/encrypt-plus",
            r#"{"plaintext":"abcdefghijkl","only_ttf":true}"#,
        )
        .await;
        assert_eq!(body["message"], "error");
        assert_eq!(body["hint"], "去重后的字符数超出上限(10)");
    }

    #[tokio::test]
    async fn encrypt_plus_returns_entities() {
        let (_, body) = post_json(
            "/api/encrypt-plus",
            r#"{"plaintext":"价格98元","only_ttf":true}"#,
        )
        .await;
        assert_eq!(body["message"], "success");
        let entities = body["response"]["html_entities"].as_object().unwrap();
        assert_eq!(entities.len(), 5);
        assert!(
            entities
                .values()
                .all(|v| v.as_str().unwrap().starts_with("&#x"))
        );
    }

    #[tokio::test]
    async fn permit_is_held_until_the_job_finishes_even_if_the_request_is_dropped() {
        let config = AppConfig {
            max_concurrency: 1,
            ..AppConfig::default()
        };
        let state = AppState::new(config, Vec::new());
        let job = || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            Ok(())
        };
        // The client goes away while the job is running.
        let dropped =
            tokio::time::timeout(std::time::Duration::from_millis(100), run_job(&state, job)).await;
        assert!(dropped.is_err());
        assert_eq!(state.jobs.available_permits(), 0);
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert_eq!(state.jobs.available_permits(), 1);
    }

    #[tokio::test]
    async fn server_side_failures_are_500_and_client_errors_200() {
        let internal = job_response::<()>(Err(ObfuscateError::FontBuild("boom".into())));
        assert_eq!(internal.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let bytes = internal.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        // Internal details stay in the log.
        assert_eq!(body["hint"], "内部错误");

        let client = job_response::<()>(Err(ObfuscateError::MissingChar('x')));
        assert_eq!(client.status(), StatusCode::OK);
    }

    #[test]
    fn bundled_base_fonts_pass_startup_validation() {
        for entry in std::fs::read_dir("base-font").unwrap() {
            let path = entry.unwrap().path();
            let data = std::fs::read(&path).unwrap();
            core::validate_base_font(&data).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        }
    }

    #[test]
    fn unusable_base_fonts_are_rejected_at_startup() {
        assert!(core::validate_base_font(b"not a font").is_err());
        // A font without outlines.
        let mut builder = write_fonts::FontBuilder::new();
        builder
            .add_table(&write_fonts::tables::maxp::Maxp::new(1))
            .unwrap();
        assert!(core::validate_base_font(&builder.build()).is_err());
    }

    #[tokio::test]
    async fn keep_all_mode_keeps_every_glyph() {
        let (_, body) = post_json(
            "/api/encrypt",
            r#"{"plaintext":"真","shadowtext":"假","only_ttf":true,"keep_all":true}"#,
        )
        .await;
        let ttf = decode(&body["response"]["base64ed"]["ttf"]);
        let font = FontRef::new(&ttf).unwrap();
        assert!(font.maxp().unwrap().num_glyphs() > 40_000);
    }
}
