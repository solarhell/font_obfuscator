mod config;
mod model;
mod server;

use std::sync::Arc;

use font_obfuscator::Obfuscator;

use crate::config::AppConfig;
use crate::server::{AppState, router};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();

    let config = AppConfig::from_env();
    let font_data = load_base_font(&config.base_font_path);
    let obfuscator = match Obfuscator::new(font_data, config.font.clone()) {
        Ok(o) => o,
        Err(e) => {
            tracing::error!("基础字体 '{}' 不可用: {e}", config.base_font_path);
            std::process::exit(1);
        }
    };
    let addr = format!("{}:{}", config.listen_addr, config.port);
    let state = Arc::new(AppState::new(obfuscator, &config));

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
