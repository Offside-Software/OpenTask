pub mod config;
pub mod db;
pub mod error;
pub mod extractors;
pub mod models;
pub mod routes;
pub mod services;

use axum::{
    extract::Request,
    http::{header, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    Extension,
};
use std::net::SocketAddr;
use std::time::Duration;
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use crate::config::Config;
use crate::routes::auth::AppState;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // 1. Initialize logging
    tracing_subscriber::registry()
        .with(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "opentask_api=debug,tower_http=info".into()))
        .with(tracing_subscriber::fmt::layer())
        .init();

    // 2. Load Configuration
    let config = Config::load();
    tracing::info!("Configuration loaded. Database target configured.");

    // 3. Initialize Database Connection Pool
    let pool = match db::create_pool(&config.database_url).await {
        Ok(p) => {
            tracing::info!("Connected to PostgreSQL database pool successfully.");
            p
        }
        Err(e) => {
            tracing::warn!("Could not connect to PostgreSQL on startup: {e}");
            tracing::info!("Falling back to offline/lazy pool initialization. Please check POSTGRESQL_DATABASE_URL.");
            let options = db::get_connect_options(&config.database_url)?;
            db::get_pool_options()
                .connect_lazy_with(options)
        }
    };

    // 4. Background Stagnation Radar loop (replaces Celery & Celery Beat)
    let stagnation_pool = pool.clone();
    let stagnation_config = config.clone();
    tokio::spawn(async move {
        // Run once after 10 seconds startup delay, then hourly
        tokio::time::sleep(Duration::from_secs(10)).await;
        let mut interval = tokio::time::interval(Duration::from_secs(3600));
        loop {
            interval.tick().await;
            if let Err(e) = services::stagnation::run_stagnation_radar(&stagnation_pool, &stagnation_config).await {
                tracing::error!("Stagnation radar task error: {:?}", e);
            }
        }
    });

    let realtime = services::realtime::RealtimeHub::new();

    // 5. Telegram 24/7 Polling Worker & Guaranteed Notification Dispatcher
    let telegram_pool = pool.clone();
    let telegram_config = config.clone();
    let telegram_realtime = realtime.clone();
    tokio::spawn(async move {
        services::telegram::run_telegram_polling(telegram_pool, telegram_config, telegram_realtime).await;
    });

    let dispatcher_pool = pool.clone();
    let dispatcher_config = config.clone();
    tokio::spawn(async move {
        services::telegram::run_telegram_alert_dispatcher(dispatcher_pool, dispatcher_config).await;
    });

    // Meeting-to-task pipeline worker
    services::meeting_pipeline::spawn_worker(pool.clone(), config.clone(), realtime.clone());

    // Scheduled 7-day PostgreSQL backup worker (opentask-api/backup)
    services::backup::spawn_backup_worker(config.clone());

    // Periodic TTL cleanup for general notifications (PR & AI Review alerts stay forever)
    let ttl_pool = pool.clone();
    let ttl_days = config.general_alert_ttl_days;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        let mut interval = tokio::time::interval(Duration::from_secs(6 * 3600));
        loop {
            interval.tick().await;
            match services::notifications::cleanup_expired_general_alerts(&ttl_pool, ttl_days).await {
                Ok(0) => {}
                Ok(n) => tracing::info!("[Alerts TTL] Pruned {n} expired general notification(s) older than {ttl_days} days"),
                Err(e) => tracing::warn!("[Alerts TTL] Cleanup failed: {e}"),
            }
        }
    });

    // 6. Setup strict CORS allowlist (Vercel, local Vite dev, Tauri desktop)
    let mut allowed_origins: Vec<HeaderValue> = vec![
        HeaderValue::from_static("https://open-task-five.vercel.app"),
        HeaderValue::from_static("http://localhost:5173"),
        HeaderValue::from_static("tauri://localhost"),
        HeaderValue::from_static("http://tauri.localhost"),
        HeaderValue::from_static("https://tauri.localhost"),
    ];
    if let Ok(extra) = std::env::var("CORS_ALLOWED_ORIGINS") {
        for origin in extra.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
            if let Ok(val) = HeaderValue::from_str(origin.trim_end_matches('/')) {
                if !allowed_origins.contains(&val) {
                    allowed_origins.push(val);
                }
            }
        }
    }

    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(allowed_origins))
        .allow_credentials(true)
        .allow_methods(AllowMethods::mirror_request())
        .allow_headers(AllowHeaders::mirror_request());

    // 7. Build Axum Router with direct-browser-access guard & HTTP logging
    let app_state = AppState {
        pool: pool.clone(),
        config: config.clone(),
        realtime,
    };

    let trace_layer = tower_http::trace::TraceLayer::new_for_http()
        .make_span_with(tower_http::trace::DefaultMakeSpan::new().level(tracing::Level::INFO))
        .on_request(tower_http::trace::DefaultOnRequest::new().level(tracing::Level::INFO))
        .on_response(tower_http::trace::DefaultOnResponse::new().level(tracing::Level::INFO))
        .on_failure(tower_http::trace::DefaultOnFailure::new().level(tracing::Level::ERROR));

    let app = routes::build_router(app_state)
        .layer(middleware::from_fn(block_direct_browser_access))
        .layer(trace_layer)
        .layer(cors)
        .layer(Extension(pool));

    // 8. Bind and Serve
    let addr = SocketAddr::from(([0, 0, 0, 0], config.port));
    tracing::info!("OpenTask Rust Tokio server listening on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

/// Block direct browser navigation to the reverse-proxied backend URL
/// (e.g. `https://env-opentask.user.cloudjkt02.com/api/opentask/`),
/// while allowing Vercel rewrites, Tauri desktop, XHR/fetch from allowed CORS origins,
/// and server-to-server webhooks.
async fn block_direct_browser_access(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let headers = req.headers();

    let x_uri = headers
        .get("x-uri")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let has_vercel_proxy = headers.contains_key("x-vercel-id")
        || headers.contains_key("x-vercel-forwarded-for");

    // Block direct root probes via the nginx /api/opentask/ prefix or cloudjkt02 host
    if path == "/" && (x_uri.starts_with("/api/opentask") || (host.contains("cloudjkt02.com") && !has_vercel_proxy)) {
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }

    // Block direct browser tab navigation (Sec-Fetch-Mode: navigate / Sec-Fetch-Dest: document)
    // except for OAuth redirect endpoints.
    let sec_fetch_mode = headers
        .get("sec-fetch-mode")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let sec_fetch_dest = headers
        .get("sec-fetch-dest")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let is_oauth_redirect = path.starts_with("/auth/")
        || path.starts_with("/api/auth/")
        || path.starts_with("/github/")
        || path.starts_with("/api/github/");

    if (sec_fetch_mode.eq_ignore_ascii_case("navigate")
        || sec_fetch_dest.eq_ignore_ascii_case("document"))
        && !is_oauth_redirect
    {
        return (StatusCode::FORBIDDEN, "Forbidden").into_response();
    }

    next.run(req).await
}
