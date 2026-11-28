//! Tiny localhost bridge so a browser extension can hand links to Wisp.
//!
//! Listens on 127.0.0.1:17890 (falling back to the next free port up to
//! 17899). Endpoints:
//!   GET  /ping  -> { ok, version, port }
//!   POST /add   -> { url, referer?, cookies?, folder?, connections? }
//!                  -> { ok, id, file_name }

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Json;
use axum::routing::{get, post};
use axum::Router;
use serde::{Deserialize, Serialize};
use tower_http::cors::{Any, CorsLayer};

use crate::engine::Engine;

const PORT_START: u16 = 17890;
const PORT_END: u16 = 17899;

#[derive(Deserialize)]
pub struct AddRequest {
    pub url: String,
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default)]
    pub cookies: Option<String>,
    #[serde(default)]
    pub cookies_netscape: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub mime: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub connections: Option<u32>,
    #[serde(default)]
    pub reject_html: Option<bool>,
    #[serde(default)]
    pub focus: Option<bool>,
    #[serde(default)]
    pub use_ytdlp: Option<bool>,
}

#[derive(Serialize)]
pub struct AddResponse {
    pub ok: bool,
    pub id: String,
    pub file_name: String,
}

#[derive(Serialize)]
pub struct ErrorResponse {
    pub ok: bool,
    pub error: String,
}

#[derive(Serialize)]
pub struct PingResponse {
    pub ok: bool,
    pub version: &'static str,
    pub port: u16,
}

#[derive(Clone)]
struct BridgeState {
    engine: Arc<Engine>,
    port: u16,
}

pub async fn start(engine: Arc<Engine>, port_holder: Arc<std::sync::Mutex<Option<u16>>>) {
    // Try to bind a port. Run the server in a background task.
    for port in PORT_START..=PORT_END {
        let addr: SocketAddr = ([127, 0, 0, 1], port).into();
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(_) => continue,
        };

        let state = BridgeState {
            engine: engine.clone(),
            port,
        };

        if let Ok(mut guard) = port_holder.lock() {
            *guard = Some(port);
        }

        let cors = CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any);

        let app = Router::new()
            .route("/ping", get(ping))
            .route("/add", post(add))
            .layer(cors)
            .with_state(state);

        tauri::async_runtime::spawn(async move {
            if let Err(err) = axum::serve(listener, app).await {
                eprintln!("wisp bridge stopped: {err}");
            }
        });

        eprintln!("wisp bridge listening on 127.0.0.1:{port}");
        return;
    }
    eprintln!("wisp bridge: could not bind any port in {PORT_START}..={PORT_END}");
}

async fn ping(State(state): State<BridgeState>) -> Json<PingResponse> {
    Json(PingResponse {
        ok: true,
        version: env!("CARGO_PKG_VERSION"),
        port: state.port,
    })
}

async fn add(
    State(state): State<BridgeState>,
    Json(req): Json<AddRequest>,
) -> Result<Json<AddResponse>, (StatusCode, Json<ErrorResponse>)> {
    let url = req.url.trim().to_string();
    if url.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                ok: false,
                error: "missing url".into(),
            }),
        ));
    }

    let should_focus = req.focus.unwrap_or(true);
    if should_focus {
        state.engine.bring_to_front();
    }

    let opts = crate::engine::AddOptions {
        folder: req.folder,
        connections: req.connections,
        referer: req.referer,
        cookies: req.cookies,
        cookies_netscape: req.cookies_netscape,
        user_agent: req.user_agent,
        suggested_name: req.file_name,
        suggested_mime: req.mime,
        reject_html: req.reject_html.unwrap_or(false),
        use_ytdlp: req.use_ytdlp.unwrap_or(false),
    };

    match state.engine.add_with_options(&url, opts).await {
        Ok(download) => {
            if should_focus {
                state.engine.bring_to_front();
            }
            Ok(Json(AddResponse {
                ok: true,
                id: download.id,
                file_name: download.file_name,
            }))
        }
        Err(message) => {
            state.engine.emit_error(&url, &message);
            Err((
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    ok: false,
                    error: message,
                }),
            ))
        }
    }
}
