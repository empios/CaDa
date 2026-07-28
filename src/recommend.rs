use std::sync::Arc;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use crate::db::Database;
use crate::embedding::OllamaEmbedder;
use tracing::{info, error};

pub struct RecommendationEngine {
    db: Arc<Database>,
    embedder: Arc<OllamaEmbedder>,
    settings_manager: Arc<crate::settings::SettingsManager>,
    last_recommended: Mutex<Option<(String, f32, u64)>>, // (file_path, score, timestamp_secs)
}

impl RecommendationEngine {
    pub fn new(db: Arc<Database>, embedder: Arc<OllamaEmbedder>, settings_manager: Arc<crate::settings::SettingsManager>) -> Self {
        Self {
            db,
            embedder,
            settings_manager,
            last_recommended: Mutex::new(None),
        }
    }

    pub fn get_last_recommended(&self) -> Option<(String, f32, u64)> {
        self.last_recommended.lock().unwrap().clone()
    }

    pub async fn trigger_recommendation(&self, active_path: &str) {
        let settings = self.settings_manager.get();
        if !settings.recommendations_enabled {
            return;
        }

        info!("trigger_recommendation: active_path={}", active_path);
        
        // Retrieve active file record
        let record = match self.db.get(active_path) {
            Ok(Some(rec)) => rec,
            _ => return,
        };
        
        if record.is_dir {
            return;
        }
        
        let text = match &record.content_text {
            Some(t) if !t.trim().is_empty() => t.clone(),
            _ => return, // No content to generate recommendations from
        };
        
        // Generate embedding for current active file text
        let embedding = match self.embedder.generate_embedding(&text).await {
            Ok(emb) => emb,
            Err(e) => {
                error!("Failed to generate embedding for recommendations: {:?}", e);
                return;
            }
        };
        
        // Search similar vectors in Turbovec index
        let (scores, ids) = self.db.search_vectors(&embedding, 5);
        
        // Find the best recommendation candidate
        let mut best_candidate: Option<(String, f32)> = None;
        
        // Get all recent interactions to filter out files that were recently accessed/modified
        let recent_interactions = self.db.get_interactions().unwrap_or_default();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        
        let threshold = settings.recommendation_threshold;
        for (idx, &id) in ids.iter().enumerate() {
            let score = scores[idx];
            
            // We want a high semantic relevance, e.g. similarity > threshold
            if score < threshold {
                continue;
            }
            
            if let Ok(Some(file_rec)) = self.db.get_by_id(id as i64) {
                if file_rec.is_dir {
                    continue;
                }
                
                // Skip if it's the active file itself
                if file_rec.path == active_path {
                    continue;
                }
                
                // Check if this file was accessed or modified recently (e.g. in the last 2 minutes)
                let was_recently_accessed = recent_interactions.iter().any(|inter| {
                    inter.file_path == file_rec.path 
                        && (now - inter.timestamp) < 120 // 2 minutes
                });
                
                if was_recently_accessed {
                    continue;
                }
                
                // We found a candidate! Since scores are sorted, the first matching one is the best
                best_candidate = Some((file_rec.path, score));
                break;
            }
        }
        
        if let Some((rec_path, score)) = best_candidate {
            let mut last_rec = self.last_recommended.lock().unwrap();
            let should_notify = match &*last_rec {
                Some((prev_path, _, prev_time)) => {
                    // Notify if it's a different file OR if 5 minutes have passed since the same recommendation
                    prev_path != &rec_path || (now - prev_time) > 300
                }
                None => true,
            };
            
            if should_notify {
                *last_rec = Some((rec_path.clone(), score, now));
                
                // Get display name (just the filename)
                let filename = Path::new(&rec_path)
                    .file_name()
                    .and_then(|f| f.to_str())
                    .unwrap_or(&rec_path);
                    
                info!("Sending recommendation notification: {} (similarity: {:.2})", filename, score);
                
                // Spawn desktop notification in OS thread
                let filename_string = filename.to_string();
                let score_pct = score * 100.0;
                std::thread::spawn(move || {
                    use notify_rust::Notification;
                    let _ = Notification::new()
                        .summary("CADA Rekomendacja Kontekstowa")
                        .body(&format!(
                            "Czy chcesz otworzyć plik {}?\nJest powiązany semantycznie z obecnym zadaniem (zgodność {:.0}%).",
                            filename_string, score_pct
                        ))
                        .icon("info")
                        .timeout(8000)
                        .show();
                });
            }
        }
    }
}
