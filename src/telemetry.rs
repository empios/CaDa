use std::collections::HashMap;
use std::sync::Mutex;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use notify::{Watcher, RecommendedWatcher, RecursiveMode, Event, EventKind};
use crate::db::Database;
use tracing::{info, error, warn};

pub struct TelemetrySystem {
    _db: Arc<Database>,
    _storage_dir: PathBuf,
    _external_paths: Vec<PathBuf>,
    _watcher: RecommendedWatcher,
}

impl TelemetrySystem {
    pub fn new(
        db: Arc<Database>,
        recommend_engine: Arc<crate::recommend::RecommendationEngine>,
        settings_manager: Arc<crate::settings::SettingsManager>,
        storage_dir: PathBuf,
        external_paths: Vec<PathBuf>,
        rt_handle: tokio::runtime::Handle,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let last_content = Arc::new(Mutex::new(HashMap::<PathBuf, String>::new()));
        
        // Pre-populate last_content cache from database
        let files_dir = storage_dir.join("files");
        if let Ok(records) = db.get_all_files() {
            let mut cache = last_content.lock().unwrap();
            for record in records {
                if !record.is_dir {
                    if let Some(content) = record.content_text {
                        let phys_path = files_dir.join(record.path.trim_start_matches('\\'));
                        cache.insert(phys_path, content);
                    }
                }
            }
        }
        
        let db_clone = db.clone();
        let recommend_engine_clone = recommend_engine.clone();
        let settings_manager_clone = settings_manager.clone();
        let storage_dir_clone = storage_dir.clone();
        let external_paths_clone = external_paths.clone();
        let last_content_clone = last_content.clone();
        let handle_clone = rt_handle.clone();
        
        // Setup watcher
        let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            match res {
                Ok(event) => {
                    Self::handle_event(
                        &db_clone,
                        &recommend_engine_clone,
                        &settings_manager_clone,
                        &storage_dir_clone,
                        &external_paths_clone,
                        &last_content_clone,
                        &handle_clone,
                        event,
                    );
                }
                Err(e) => {
                    error!("Watch error: {:?}", e);
                }
            }
        })?;
        
        // Watch storage files directory
        let files_dir = storage_dir.join("files");
        if files_dir.exists() {
            watcher.watch(&files_dir, RecursiveMode::Recursive)?;
            info!("Watching virtual files dir: {:?}", files_dir);
        } else {
            // Create if it doesn't exist yet
            std::fs::create_dir_all(&files_dir)?;
            watcher.watch(&files_dir, RecursiveMode::Recursive)?;
            info!("Created and watching virtual files dir: {:?}", files_dir);
        }
        
        // Watch external paths
        for path in &external_paths {
            if path.exists() {
                watcher.watch(path, RecursiveMode::Recursive)?;
                info!("Watching external path: {:?}", path);
            } else {
                warn!("External path does not exist, not watching: {:?}", path);
            }
        }
        
        Ok(Self {
            _db: db,
            _storage_dir: storage_dir,
            _external_paths: external_paths,
            _watcher: watcher,
        })
    }

    fn handle_event(
        db: &Arc<Database>,
        recommend_engine: &Arc<crate::recommend::RecommendationEngine>,
        settings_manager: &Arc<crate::settings::SettingsManager>,
        storage_dir: &Path,
        _external_paths: &[PathBuf],
        last_content: &Arc<Mutex<HashMap<PathBuf, String>>>,
        rt_handle: &tokio::runtime::Handle,
        event: Event,
    ) {
        info!("Received notify event: {:?}", event.kind);
        let (event_type, is_modify) = match event.kind {
            EventKind::Access(_) => ("access", false),
            EventKind::Modify(notify::event::ModifyKind::Data(_)) => ("modify", true),
            EventKind::Modify(notify::event::ModifyKind::Any) => ("modify", true),
            EventKind::Create(_) => ("create", true),
            EventKind::Remove(_) => ("delete", false),
            _ => return, // ignore other events
        };
        
        for path in event.paths {
            let db = db.clone();
            let recommend_engine = recommend_engine.clone();
            let settings_manager = settings_manager.clone();
            let storage_dir = storage_dir.to_path_buf();
            let last_content = last_content.clone();
            let path_clone = path.clone();
            let event_type = event_type.to_string();
            let rt_handle_clone = rt_handle.clone();
            
            // Spawn task using the Tokio runtime handle
            rt_handle.spawn(async move {
                if is_modify {
                    // Wait a bit to let the file write finish and avoid locked files
                    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
                }
                
                Self::process_file_event(
                    &db,
                    &recommend_engine,
                    &settings_manager,
                    &storage_dir,
                    &last_content,
                    path_clone,
                    &event_type,
                    is_modify,
                    &rt_handle_clone,
                ).await;
            });
        }
    }

    async fn process_file_event(
        db: &Arc<Database>,
        recommend_engine: &Arc<crate::recommend::RecommendationEngine>,
        settings_manager: &Arc<crate::settings::SettingsManager>,
        storage_dir: &Path,
        last_content: &Arc<Mutex<HashMap<PathBuf, String>>>,
        path: PathBuf,
        event_type: &str,
        is_modify: bool,
        rt_handle: &tokio::runtime::Handle,
    ) {
        info!("process_file_event starting: path={:?} event_type={} is_modify={}", path, event_type, is_modify);
        let files_dir = storage_dir.join("files");
        let virtual_path = get_virtual_path(&path, &files_dir);
        
        let log_path = match &virtual_path {
            Some(vpath) => vpath.clone(),
            None => path.to_string_lossy().to_string(),
        };
        
        if event_type == "delete" {
            if let Err(e) = db.log_interaction(&log_path, event_type, None, Some("Usunięto plik")) {
                error!("Failed to log delete interaction for {}: {:?}", log_path, e);
            } else {
                info!("Logged telemetry event: delete {}", log_path);
                Self::trigger_profile_update(db, storage_dir, rt_handle);
            }
            let mut cache = last_content.lock().unwrap();
            cache.remove(&path);
            return;
        }
        
        if !is_modify && !path.is_file() {
            return;
        }
        
        if is_modify {
            // Read file content
            let file_data = match tokio::fs::read(&path).await {
                Ok(data) => data,
                Err(e) => {
                    // Retry once if file was locked
                    tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;
                    match tokio::fs::read(&path).await {
                        Ok(data) => data,
                        Err(_) => {
                            warn!("Could not read file {:?} for diff: {:?}", path, e);
                            return;
                        }
                    }
                }
            };
            
            let new_content = match String::from_utf8(file_data) {
                Ok(text) => text,
                Err(_) => {
                    // Non-text files: just log modification without diff
                    if let Err(e) = db.log_interaction(&log_path, event_type, Some("Binary/Non-UTF8 file modified"), Some("Zaktualizowano plik binarny")) {
                        error!("Failed to log binary modify interaction for {}: {:?}", log_path, e);
                    } else {
                        info!("Logged telemetry event: modify {} (binary)", log_path);
                        Self::trigger_profile_update(db, storage_dir, rt_handle);
                    }
                    return;
                }
            };
            
            let mut old_content_opt = None;
            
            // Check in-memory cache to prevent duplicate logs
            {
                let mut cache = last_content.lock().unwrap();
                if let Some(last) = cache.get(&path) {
                    if last == &new_content {
                        return;
                    }
                    old_content_opt = Some(last.clone());
                }
                cache.insert(path.clone(), new_content.clone());
            }
            
            // Get old content (fallback to empty if not found in cache)
            let old_content = old_content_opt.unwrap_or_default();
            
            // Compute diff using similar
            let diff_details = compute_diff(&old_content, &new_content);
            if !diff_details.is_empty() {
                let logged_id = match db.log_interaction(&log_path, event_type, Some(&diff_details), None) {
                    Ok(id) => {
                        info!("Logged telemetry event: modify {} with diff length {}", log_path, diff_details.len());
                        Self::trigger_profile_update(db, storage_dir, rt_handle);
                        Some(id)
                    }
                    Err(e) => {
                        error!("Failed to log modify interaction for {}: {:?}", log_path, e);
                        None
                    }
                };
                
                if let Some(id) = logged_id {
                    let db_clone = db.clone();
                    let diff_clone = diff_details.clone();
                    let settings_manager_clone = settings_manager.clone();
                    rt_handle.spawn(async move {
                        if let Err(e) = generate_and_save_summary(&db_clone, id, &diff_clone, settings_manager_clone).await {
                            warn!("Failed to generate summary for interaction {}: {:?}", id, e);
                        }
                    });
                    
                    let rec_engine_clone = recommend_engine.clone();
                    let log_path_clone = log_path.clone();
                    rt_handle.spawn(async move {
                        rec_engine_clone.trigger_recommendation(&log_path_clone).await;
                    });
                }
            }
        } else {
            // Access (open) or Create (without modify)
            let default_summary = if event_type == "create" { "Stworzono plik" } else { "Otwarto plik" };
            if let Err(e) = db.log_interaction(&log_path, event_type, None, Some(default_summary)) {
                error!("Failed to log {} interaction for {}: {:?}", event_type, log_path, e);
            } else {
                info!("Logged telemetry event: {} {}", event_type, log_path);
                Self::trigger_profile_update(db, storage_dir, rt_handle);
                
                let rec_engine_clone = recommend_engine.clone();
                let log_path_clone = log_path.clone();
                rt_handle.spawn(async move {
                    rec_engine_clone.trigger_recommendation(&log_path_clone).await;
                });
            }
        }
    }

    fn trigger_profile_update(db: &Arc<Database>, storage_dir: &Path, rt_handle: &tokio::runtime::Handle) {
        let db = db.clone();
        let storage_dir = storage_dir.to_path_buf();
        rt_handle.spawn(async move {
            match crate::profile::BehavioralProfile::generate(&db) {
                Ok(profile) => {
                    if let Err(e) = crate::profile::save_encrypted_profile(&storage_dir, &profile) {
                        error!("Failed to save encrypted profile on telemetry event: {:?}", e);
                    }
                }
                Err(e) => {
                    error!("Failed to generate behavioral profile on telemetry event: {:?}", e);
                }
            }
        });
    }
}

async fn generate_and_save_summary(
    db: &Database,
    id: i64,
    diff: &str,
    settings_manager: Arc<crate::settings::SettingsManager>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let client = reqwest::Client::new();
    
    let prompt = format!(
        "Przeanalizuj poniższe zmiany w pliku (Myers diff) i opisz je bardzo krótko (jednym zdaniem) w języku polskim, np. 'Dodano nową funkcję' lub 'Poprawiono literówkę'. Skup się wyłącznie na zmianach.\n\nChanges:\n{}",
        diff
    );
    
    let settings = settings_manager.get();
    let model = select_ollama_model(&client, &settings.target_model).await;
    info!("Using Ollama model '{}' for change summary generation", model);
    
    let req_body = serde_json::json!({
        "model": model,
        "prompt": prompt,
        "stream": false
    });
    
    if let Ok(resp) = client.post("http://localhost:11434/api/generate")
        .json(&req_body)
        .send()
        .await 
    {
        if resp.status().is_success() {
            if let Ok(resp_json) = resp.json::<serde_json::Value>().await {
                if let Some(text) = resp_json.get("response").and_then(|v| v.as_str()) {
                    let clean_summary = text.trim().replace("\n", " ");
                    db.update_interaction_summary(id, &clean_summary)?;
                    info!("Successfully generated summary for interaction {}: {}", id, clean_summary);
                    return Ok(());
                }
            }
        }
    }
    
    // Fallback if Ollama generation is unsuccessful or model is missing
    let default_summary = if diff.contains("+ ") && diff.contains("- ") {
        "Zmodyfikowano i dodano linie tekstu"
    } else if diff.contains("+ ") {
        "Dodano nowe linie tekstu"
    } else if diff.contains("- ") {
        "Usunięto linie tekstu"
    } else {
        "Zaktualizowano plik"
    };
    db.update_interaction_summary(id, default_summary)?;
    info!("Ollama summary generation failed or fallback triggered. Saved default summary: {}", default_summary);
    Ok(())
}

async fn select_ollama_model(client: &reqwest::Client, preferred_model: &str) -> String {
    if let Ok(resp) = client.get("http://localhost:11434/api/tags").send().await {
        if resp.status().is_success() {
            if let Ok(resp_json) = resp.json::<serde_json::Value>().await {
                if let Some(models) = resp_json.get("models").and_then(|m| m.as_array()) {
                    // Try to find the user's preferred model
                    for m in models {
                        if let Some(name) = m.get("name").and_then(|n| n.as_str()) {
                            if name == preferred_model {
                                return name.to_string();
                            }
                        }
                    }
                    // Fallback to any non-embedding model
                    for m in models {
                        if let Some(name) = m.get("name").and_then(|n| n.as_str()) {
                            if name != "embeddinggemma:latest" && !name.contains("embedding") {
                                return name.to_string();
                            }
                        }
                    }
                }
            }
        }
    }
    preferred_model.to_string()
}

fn get_virtual_path(phys_path: &Path, base_dir: &Path) -> Option<String> {
    let phys_str = phys_path.to_string_lossy().to_string();
    let base_str = base_dir.to_string_lossy().to_string();
    
    // Lowcase clean comparison to handle Windows drive letter and path case-insensitivity
    let phys_low = phys_str.to_lowercase();
    let base_low = base_str.to_lowercase();
    
    let phys_low_clean = phys_low.strip_prefix(r"\\?\").unwrap_or(&phys_low);
    let base_low_clean = base_low.strip_prefix(r"\\?\").unwrap_or(&base_low);
    
    if phys_low_clean.starts_with(base_low_clean) {
        // Strip base prefix characters from original path to preserve casing
        let phys_prefix_len = phys_str.len() - phys_low_clean.len();
        let strip_len = phys_prefix_len + base_low_clean.len();
        
        if strip_len <= phys_str.len() {
            let rel_part = &phys_str[strip_len..];
            let mut rel_str = rel_part.replace("/", "\\");
            if !rel_str.starts_with('\\') {
                rel_str = format!("\\{}", rel_str);
            }
            return Some(rel_str);
        }
    }
    None
}

fn compute_diff(old: &str, new: &str) -> String {
    use similar::{ChangeTag, TextDiff};
    let diff = TextDiff::from_lines(old, new);
    let mut diff_str = String::new();
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Delete => {
                diff_str.push_str("- ");
                diff_str.push_str(change.value());
                if !change.value().ends_with('\n') {
                    diff_str.push('\n');
                }
            }
            ChangeTag::Insert => {
                diff_str.push_str("+ ");
                diff_str.push_str(change.value());
                if !change.value().ends_with('\n') {
                    diff_str.push('\n');
                }
            }
            ChangeTag::Equal => {}
        }
    }
    diff_str
}
