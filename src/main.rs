mod error;
mod fs;
mod db;
mod embedding;
mod api;
mod telemetry;
mod profile;
mod recommend;
mod tauri_app;
mod settings;
mod clip_model;
mod office;
mod mmr;
mod mcp;
pub mod audio;


use std::sync::Arc;
use std::path::PathBuf;
use tracing::{info, error};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.contains(&"--daemon".to_string()) {
        // Redirect daemon logs to daemon.log in the current directory
        let log_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(true)
            .open("daemon.log")?;

        tracing_subscriber::fmt()
            .with_writer(log_file)
            .init();

        info!("CADA Daemon starting...");

        // Initialize WinFSP on Windows
        #[cfg(target_os = "windows")]
        let _init = {
            let init_guard = winfsp::winfsp_init_or_die();
            info!("WinFSP initialized successfully.");
            init_guard
        };

        // Determine storage directory and create it
        let storage_dir = PathBuf::from("c:\\Users\\empios\\Documents\\cada\\.cada_storage");
        std::fs::create_dir_all(&storage_dir)?;

        // Initialize Settings Manager
        let settings_manager = Arc::new(settings::SettingsManager::new(storage_dir.clone()));

        // Open/Create SQLite Database & Turbovec Index
        let db_path = storage_dir.join("cada.db");
        let index_path = storage_dir.join("cada.tvim");
        let db = Arc::new(db::Database::new(db_path, index_path)?);
        info!("Database initialized successfully.");

        // Setup Ollama Embedder (using embeddinggemma:latest)
        let embedder = Arc::new(embedding::OllamaEmbedder::new("embeddinggemma:latest".to_string()));

        // Create tokio runtime for background async tasks
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;

        // Load CLIP embedder (requires tokio runtime to run downloads)
        let clip_embedder = rt.block_on(async {
            Arc::new(clip_model::ClipEmbedder::new(&storage_dir).await.expect("Failed to initialize CLIP model"))
        });

        // Create channel for background indexing
        let (tx, rx) = tokio::sync::mpsc::channel::<String>(100);

        // Start background indexing worker
        let db_worker = db.clone();
        let embedder_worker = embedder.clone();
        let clip_worker = clip_embedder.clone();
        let storage_worker = storage_dir.join("files");
        let settings_worker = settings_manager.clone();
        rt.spawn(async move {
            embedding::start_indexing_worker(db_worker, embedder_worker, clip_worker, storage_worker, settings_worker, rx);
        });

        // Setup recommendation engine
        let recommend_engine = Arc::new(recommend::RecommendationEngine::new(db.clone(), embedder.clone(), settings_manager.clone()));

        // Start filesystem telemetry watcher
        let telemetry_dir = storage_dir.clone();
        let db_telemetry = db.clone();
        let rt_handle = rt.handle().clone();
        let recommend_telemetry = recommend_engine.clone();
        let _telemetry = telemetry::TelemetrySystem::new(db_telemetry, recommend_telemetry, settings_manager.clone(), telemetry_dir, vec![], rt_handle)?;
        info!("Telemetry system started successfully.");

        // Initialize MCP Manager
        let mcp_manager = Arc::new(mcp::McpManager::new(settings_manager.clone()));
        let mcp_startup = mcp_manager.clone();
        rt.block_on(async {
            if let Err(e) = mcp_startup.sync_with_settings().await {
                error!("Failed to sync MCP manager on startup: {:?}", e);
            }
        });

        // Start Axum Retrieve-Summary API server on port 3000
        let api_state = api::ApiState {
            db: db.clone(),
            embedder: embedder.clone(),
            clip_embedder: clip_embedder.clone(),
            recommend_engine: recommend_engine.clone(),
            settings_manager: settings_manager.clone(),
            mcp_manager: mcp_manager.clone(),
        };
        rt.spawn(async move {
            api::start_api_server(api_state, 3000).await;
        });

        #[cfg(target_os = "windows")]
        {
            let db_clone = db.clone();
            let storage_clone = storage_dir.clone();
            let tx_clone = tx.clone();
            std::thread::spawn(move || {
                if let Err(e) = fs::mount_vfs("X:", db_clone, storage_clone, tx_clone) {
                    error!("VFS Error: {:?}", e);
                }
            });
            info!("Virtual disk X: mounting in background...");
        }
        #[cfg(not(target_os = "windows"))]
        info!("Virtual disk is disabled on non-Windows platforms.");

        info!("CADA Daemon running. Press Ctrl+C to exit.");
        rt.block_on(async {
            let _ = tokio::signal::ctrl_c().await;
        });

        info!("Shutdown signal received. Stopping VFS and MCP servers...");
        #[cfg(target_os = "windows")]
        crate::fs::winfsp::RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);

        // Stop all MCP server processes
        let mcp_shutdown = mcp_manager.clone();
        rt.block_on(async {
            mcp_shutdown.stop_all().await;
        });

        // Shutdown tokio runtime
        rt.shutdown_background();
        info!("CADA Daemon stopped.");
        Ok(())
    } else {
        // Initialize logging for GUI to stdout/stderr
        let _ = tracing_subscriber::fmt::try_init();
        tauri_app::run_tauri_app()
    }
}
