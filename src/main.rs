mod auth;
mod db;
mod email;
mod epub_gen;
mod feed;
#[cfg(feature = "mem_opt")]
mod image;
#[cfg(not(feature = "mem_opt"))]
#[path = "image_inmem.rs"]
mod image;
mod models;
mod opds;
mod processor;
mod scheduler;
mod util;
mod handlers;
mod routes;
mod templates;
mod summary;

use crate::models::AppState;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as TokioMutex;
use tracing::info;
use tracing_subscriber::{fmt, EnvFilter};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use db::schema_init;

#[cfg(feature = "alternative-alloc")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[tokio::main]
async fn main() {
    #[cfg(feature = "mem_opt")]
    let _vips_app = libvips::VipsApp::new("rsspub", false).expect("Failed to initialize libvips");
    #[cfg(feature = "alternative-alloc")]
    tikv_jemalloc_ctl::background_thread::write(true).expect("failed to enable background threads");

    tracing_subscriber::registry()
        .with(fmt::layer())
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| "rsspub=info".into()))
        .init();

    let auth = auth::AuthConfig::from_env().expect("Invalid authentication configuration");
    let conn = schema_init::init_db("./db/rpub.db").expect("Failed to initialize database");
    {
        let mut config = db::get_general_config(&conn, db::LOCAL_USER_ID).unwrap_or_default();
        config.user_agent = db::get_user_agent(&conn).unwrap_or_default();
        util::client::init_client_from_config(&config);
    }
    match util::move_legacy_epubs(
        std::path::Path::new(util::EPUB_OUTPUT_DIR),
        &util::user_epub_dir(db::LOCAL_USER_ID),
    ) {
        Ok(0) => {}
        Ok(moved) => info!("Moved {} existing EPUBs into the local user's directory", moved),
        Err(e) => tracing::error!("Failed to move existing EPUBs: {}", e),
    }
    let db_mutex = Arc::new(Mutex::new(conn));
    let sched = scheduler::init_scheduler(db_mutex.clone())
        .await
        .expect("Failed to initialize scheduler");

    let state = Arc::new(AppState {
        db: db_mutex.clone(),
        scheduler: Arc::new(TokioMutex::new(sched)),
        http_client: util::get_client().clone(),
        auth: Arc::new(auth),
    });

    tokio::fs::create_dir_all(util::EPUB_OUTPUT_DIR).await.unwrap();

    info!("Running startup cleanup...");
    if let Err(e) = scheduler::cleanup_old_files(db_mutex.clone()).await {
        tracing::error!("Startup cleanup failed: {}", e);
    }

    let app = routes::create_router(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], 3000));
    info!("Listening on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
