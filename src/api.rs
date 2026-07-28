use axum::{
    routing::{get, post},
    Json, Router, extract::State,
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::net::SocketAddr;
use std::path::Path;
use tokio_stream::StreamExt;

#[derive(Clone)]
pub struct ApiState {
    pub db: Arc<crate::db::Database>,
    pub embedder: Arc<crate::embedding::OllamaEmbedder>,
    pub clip_embedder: Arc<crate::clip_model::ClipEmbedder>,
    pub recommend_engine: Arc<crate::recommend::RecommendationEngine>,
    pub settings_manager: Arc<crate::settings::SettingsManager>,
    pub mcp_manager: Arc<crate::mcp::McpManager>,
}

#[derive(Deserialize)]
pub struct SearchRequest {
    pub query: String,
}

#[derive(Serialize, Deserialize)]
pub struct SearchResult {
    pub path: String,
    pub score: f32,
    pub is_dir: bool,
    pub size: u64,
    pub tags: Option<String>,
}

#[derive(Serialize)]
pub struct StatusResponse {
    pub status: String,
    pub indexed_files_count: usize,
}

#[derive(Serialize)]
pub struct OllamaCheckResponse {
    pub running: bool,
    pub models: Vec<String>,
}

#[derive(Deserialize)]
pub struct RagRequest {
    pub query: String,
}

#[derive(Serialize, Deserialize)]
pub struct RagResponse {
    pub answer: String,
    pub sources: Vec<String>,
}

#[derive(Deserialize)]
pub struct OpenRequest {
    pub path: String,
}

#[derive(Serialize, Deserialize)]
pub struct RecommendationItem {
    pub path: String,
    pub name: String,
    pub score: f32,
}

#[derive(Serialize, Deserialize)]
pub struct RecommendationsResponse {
    pub recommendations: Vec<RecommendationItem>,
}

async fn handle_status(State(state): State<ApiState>) -> Json<StatusResponse> {
    let count = state.db.get_indexed_count().unwrap_or(0);
    Json(StatusResponse {
        status: "OK".to_string(),
        indexed_files_count: count,
    })
}

async fn handle_check_ollama() -> Json<OllamaCheckResponse> {
    let client = reqwest::Client::new();
    match client.get("http://localhost:11434/api/tags").send().await {
        Ok(resp) => {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<serde_json::Value>().await {
                    let mut models = Vec::new();
                    if let Some(models_arr) = val.get("models").and_then(|m| m.as_array()) {
                        for m in models_arr {
                            if let Some(name) = m.get("name").and_then(|n| n.as_str()) {
                                models.push(name.to_string());
                            }
                        }
                    }
                    return Json(OllamaCheckResponse {
                        running: true,
                        models,
                    });
                }
            }
            Json(OllamaCheckResponse {
                running: true,
                models: vec![],
            })
        }
        Err(_) => Json(OllamaCheckResponse {
            running: false,
            models: vec![],
        }),
    }
}

fn parse_query_tag(query: &str) -> (Option<String>, String) {
    let mut target_tag = None;
    let mut clean_words = Vec::new();
    for word in query.split_whitespace() {
        if word.starts_with('#') && word.len() > 1 {
            target_tag = Some(word[1..].to_string());
        } else {
            clean_words.push(word);
        }
    }
    let clean_query = clean_words.join(" ");
    (target_tag, clean_query)
}

async fn handle_search(
    State(state): State<ApiState>,
    Json(payload): Json<SearchRequest>,
) -> Result<Json<Vec<SearchResult>>, axum::http::StatusCode> {
    tracing::info!("Received semantic search query: '{}'", payload.query);

    let (tag_filter, mut clean_query) = parse_query_tag(&payload.query);
    if clean_query.trim().is_empty() {
        if let Some(ref tag) = tag_filter {
            clean_query = tag.clone();
        }
    }

    // 1. Generate Gemma text query embedding
    let gemma_vector = state.embedder.generate_embedding(&clean_query).await.map_err(|e| {
        tracing::error!("Failed to generate Gemma query embedding: {}", e);
        axum::http::StatusCode::INTERNAL_SERVER_ERROR
    })?;

    // 2. Generate CLIP text query embedding
    let clip_vector = state.clip_embedder.get_text_embedding(&clean_query).map_err(|e| {
        tracing::error!("Failed to generate CLIP query embedding: {}", e);
        axum::http::StatusCode::INTERNAL_SERVER_ERROR
    })?;

    // Search Turbovec for both (top 20 for Gemma, top 20 for CLIP)
    let (gemma_scores, gemma_ids) = state.db.search_vectors(&gemma_vector, 20);
    let (clip_scores, clip_ids) = state.db.search_vectors(&clip_vector, 20);

    let mut results = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();

    // Process Gemma candidates (exclude images)
    for i in 0..gemma_ids.len() {
        let id = gemma_ids[i];
        let score = gemma_scores[i];
        
        if let Ok(Some(record)) = state.db.get_by_id(id as i64) {
            let base_path = if let Some(idx) = record.path.find("#chunk_") {
                record.path[..idx].to_string()
            } else {
                record.path.clone()
            };

            if is_image_path(&base_path) {
                continue; // Exclude images from Gemma results
            }

            if seen_paths.contains(&base_path) {
                continue;
            }

            if let Ok(Some(parent_record)) = state.db.get(&base_path) {
                if let Some(ref filter_tag) = tag_filter {
                    let has_tag = if let Some(ref record_tags) = parent_record.tags {
                        record_tags.split(',').any(|t| t.trim().eq_ignore_ascii_case(filter_tag))
                    } else {
                        false
                    };
                    if !has_tag {
                        continue;
                    }
                }
                seen_paths.insert(base_path.clone());
                results.push(SearchResult {
                    path: parent_record.path,
                    score,
                    is_dir: parent_record.is_dir,
                    size: parent_record.size,
                    tags: parent_record.tags,
                });
            } else {
                if let Some(ref filter_tag) = tag_filter {
                    let has_tag = if let Some(ref record_tags) = record.tags {
                        record_tags.split(',').any(|t| t.trim().eq_ignore_ascii_case(filter_tag))
                    } else {
                        false
                    };
                    if !has_tag {
                        continue;
                    }
                }
                seen_paths.insert(base_path.clone());
                results.push(SearchResult {
                    path: base_path,
                    score,
                    is_dir: record.is_dir,
                    size: record.size,
                    tags: record.tags,
                });
            }
        }
    }

    // Process CLIP candidates (only images)
    for i in 0..clip_ids.len() {
        let id = clip_ids[i];
        let score = clip_scores[i];
        
        if let Ok(Some(record)) = state.db.get_by_id(id as i64) {
            let base_path = if let Some(idx) = record.path.find("#chunk_") {
                record.path[..idx].to_string()
            } else {
                record.path.clone()
            };

            if !is_image_path(&base_path) {
                continue; // Exclude non-images from CLIP results
            }

            if seen_paths.contains(&base_path) {
                continue;
            }

            if let Ok(Some(parent_record)) = state.db.get(&base_path) {
                if let Some(ref filter_tag) = tag_filter {
                    let has_tag = if let Some(ref record_tags) = parent_record.tags {
                        record_tags.split(',').any(|t| t.trim().eq_ignore_ascii_case(filter_tag))
                    } else {
                        false
                    };
                    if !has_tag {
                        continue;
                    }
                }
                seen_paths.insert(base_path.clone());
                results.push(SearchResult {
                    path: parent_record.path,
                    score,
                    is_dir: parent_record.is_dir,
                    size: parent_record.size,
                    tags: parent_record.tags,
                });
            } else {
                if let Some(ref filter_tag) = tag_filter {
                    let has_tag = if let Some(ref record_tags) = record.tags {
                        record_tags.split(',').any(|t| t.trim().eq_ignore_ascii_case(filter_tag))
                    } else {
                        false
                    };
                    if !has_tag {
                        continue;
                    }
                }
                seen_paths.insert(base_path.clone());
                results.push(SearchResult {
                    path: base_path,
                    score,
                    is_dir: record.is_dir,
                    size: record.size,
                    tags: record.tags,
                });
            }
        }
    }

    // Sort combined results by score descending
    results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));

    Ok(Json(results))
}

fn is_image_path(path: &str) -> bool {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "bmp")
}

async fn handle_interactions(
    State(state): State<ApiState>,
) -> Result<Json<Vec<crate::db::InteractionRecord>>, axum::http::StatusCode> {
    match state.db.get_interactions() {
        Ok(records) => Ok(Json(records)),
        Err(e) => {
            tracing::error!("Failed to fetch interactions: {:?}", e);
            Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn handle_profile(
    State(state): State<ApiState>,
) -> Result<Json<crate::profile::BehavioralProfile>, axum::http::StatusCode> {
    let storage_dir = state.db.storage_dir();
    
    let profile = crate::profile::BehavioralProfile::generate(&state.db).map_err(|e| {
        tracing::error!("Failed to generate behavioral profile: {:?}", e);
        axum::http::StatusCode::INTERNAL_SERVER_ERROR
    })?;
    
    if let Err(e) = crate::profile::save_encrypted_profile(storage_dir, &profile) {
        tracing::error!("Failed to save encrypted profile: {:?}", e);
        return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    }
    
    match crate::profile::load_encrypted_profile(storage_dir) {
        Ok(loaded_profile) => Ok(Json(loaded_profile)),
        Err(e) => {
            tracing::error!("Failed to load/decrypt profile from disk: {:?}", e);
            Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

// Removed legacy spotlight web routes

async fn handle_rag_query(
    State(state): State<ApiState>,
    Json(payload): Json<RagRequest>,
) -> Result<axum::response::Response, axum::http::StatusCode> {
    tracing::info!("Received RAG query: '{}'", payload.query);
    
    let (tag_filter, mut clean_query) = parse_query_tag(&payload.query);
    if clean_query.trim().is_empty() {
        if let Some(ref tag) = tag_filter {
            clean_query = tag.clone();
        }
    }

    let query_vector = match state.embedder.generate_embedding(&clean_query).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!("Failed to generate query embedding for RAG: {:?}", e);
            return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    
    let settings = state.settings_manager.get();

    // Check for QA Cache Hit
    if settings.qa_cache_enabled {
        let (qa_scores, qa_ids) = state.db.search_vectors(&query_vector, 1);
        if !qa_ids.is_empty() {
            let best_id = qa_ids[0];
            let best_score = qa_scores[0];
            if best_score >= settings.qa_cache_threshold {
                if let Ok(Some(record)) = state.db.get_by_id(best_id as i64) {
                    if record.path.contains("#qa_") {
                        if let Ok(Some(cached_answer)) = state.db.get_qa_answer(best_id as i64) {
                            tracing::info!("QA Cache Hit! Path: {}, Score: {:.4}", record.path, best_score);
                            
                            let (response_stream, status_code) = stream_cached_qa_answer(record.path.clone(), cached_answer);
                            
                            let response = axum::response::Response::builder()
                                .header(axum::http::header::CONTENT_TYPE, "application/x-ndjson")
                                .header(axum::http::header::CACHE_CONTROL, "no-cache")
                                .header(axum::http::header::CONNECTION, "keep-alive")
                                .status(status_code)
                                .body(response_stream)
                                .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
                            return Ok(response);
                        }
                    }
                }
            }
        }
    }
    
    // Fetch candidates
    let mut filtered_candidates = Vec::new(); // (id, vector, similarity)
    let mut record_map = std::collections::HashMap::new();

    if settings.hybrid_search_enabled {
        let (sem_scores, sem_ids) = state.db.search_vectors(&query_vector, 20);
        let fts_results = state.db.search_fts(&clean_query, 20).unwrap_or_default();

        // Perform Reciprocal Rank Fusion (RRF)
        let mut rrf_scores = std::collections::HashMap::new();
        for (rank, &id) in sem_ids.iter().enumerate() {
            let entry = rrf_scores.entry(id).or_insert(0.0);
            *entry += 1.0 / (60.0 + (rank + 1) as f32);
        }
        for (rank, &(id, _)) in fts_results.iter().enumerate() {
            let entry = rrf_scores.entry(id as u64).or_insert(0.0);
            *entry += 1.0 / (60.0 + (rank + 1) as f32);
        }

        // Sort candidates by RRF score descending
        let mut combined: Vec<(u64, f32)> = rrf_scores.into_iter().collect();
        combined.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        // Process combined candidates
        let candidate_count = if settings.mmr_enabled { 15 } else { 5 };
        for (id, _rrf) in combined.into_iter().take(candidate_count * 2) {
            if let Ok(Some(record)) = state.db.get_by_id(id as i64) {
                if !record.is_dir {
                    let base_path = if let Some(idx) = record.path.find("#chunk_") {
                        record.path[..idx].to_string()
                    } else {
                        record.path.clone()
                    };

                    if is_image_path(&base_path) {
                        continue;
                    }

                    let record_to_check = match state.db.get(&base_path) {
                        Ok(Some(parent)) => parent,
                        _ => record.clone(),
                    };

                    if let Some(ref filter_tag) = tag_filter {
                        let has_tag = if let Some(ref record_tags) = record_to_check.tags {
                            record_tags.split(',').any(|t| t.trim().eq_ignore_ascii_case(filter_tag))
                        } else {
                            false
                        };
                        if !has_tag {
                            continue;
                        }
                    }

                    let is_found_semantically = sem_ids.contains(&id);
                    let is_found_by_fts = fts_results.iter().any(|&(fts_id, _)| fts_id as u64 == id);

                    let mut semantic_score = 0.0;
                    if is_found_semantically {
                        if let Some(pos) = sem_ids.iter().position(|&x| x == id) {
                            semantic_score = sem_scores[pos];
                        }
                    }

                    let vector = if settings.mmr_enabled || !is_found_semantically {
                        match state.db.get_vector(id) {
                            Ok(Some(v)) => v,
                            _ => vec![0.0; 768],
                        }
                    } else {
                        Vec::new()
                    };

                    if !is_found_semantically && is_found_by_fts && !vector.is_empty() {
                        semantic_score = crate::mmr::cosine_similarity(&vector, &query_vector);
                    }

                    // FTS matches bypass the search threshold, semantic-only matches must pass it
                    if is_found_semantically && !is_found_by_fts && semantic_score < settings.search_threshold {
                        continue;
                    }

                    filtered_candidates.push((id, vector, semantic_score));
                    record_map.insert(id, (record, semantic_score));
                }
            }
        }
    } else {
        // Traditional vector-only search fallback
        let candidate_count = if settings.mmr_enabled { 15 } else { 5 };
        let (scores, ids) = state.db.search_vectors(&query_vector, candidate_count);

        for i in 0..ids.len() {
            let id = ids[i];
            let score = scores[i];
            if score < settings.search_threshold {
                continue;
            }

            if let Ok(Some(record)) = state.db.get_by_id(id as i64) {
                if !record.is_dir {
                    let base_path = if let Some(idx) = record.path.find("#chunk_") {
                        record.path[..idx].to_string()
                    } else {
                        record.path.clone()
                    };

                    if is_image_path(&base_path) {
                        continue;
                    }

                    let record_to_check = match state.db.get(&base_path) {
                        Ok(Some(parent)) => parent,
                        _ => record.clone(),
                    };

                    if let Some(ref filter_tag) = tag_filter {
                        let has_tag = if let Some(ref record_tags) = record_to_check.tags {
                            record_tags.split(',').any(|t| t.trim().eq_ignore_ascii_case(filter_tag))
                        } else {
                            false
                        };
                        if !has_tag {
                            continue;
                        }
                    }

                    let vector = if settings.mmr_enabled {
                        match state.db.get_vector(id) {
                            Ok(Some(v)) => v,
                            _ => vec![0.0; 768],
                        }
                    } else {
                        Vec::new()
                    };

                    filtered_candidates.push((id, vector, score));
                    record_map.insert(id, (record, score));
                }
            }
        }
    }

    let selected_ids = if settings.mmr_enabled {
        crate::mmr::calculate_mmr(&filtered_candidates, settings.mmr_lambda, 5)
    } else {
        filtered_candidates.iter().take(5).map(|&(id, _, _)| id).collect::<Vec<_>>()
    };

    let mut sources = Vec::new();
    let mut context_text = String::new();
    let mut seen_sources = std::collections::HashSet::new();

    for id in &selected_ids {
        if let Some((record, _)) = record_map.get(id) {
            let base_path = if let Some(idx) = record.path.find("#chunk_") {
                record.path[..idx].to_string()
            } else {
                record.path.clone()
            };

            if !seen_sources.contains(&base_path) {
                seen_sources.insert(base_path.clone());
                sources.push(base_path.clone());
            }
        }
    }

    if settings.spd_rag_enabled && !sources.is_empty() {
        tracing::info!("Starting SPD-RAG multi-agent synthesis for {} files", sources.len());
        let client = reqwest::Client::new();
        let model = select_ollama_model(&client, &settings.target_model).await;

        // Group selected chunks by base_path
        let mut doc_chunks: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        for id in &selected_ids {
            if let Some((record, _)) = record_map.get(id) {
                let base_path = if let Some(idx) = record.path.find("#chunk_") {
                    record.path[..idx].to_string()
                } else {
                    record.path.clone()
                };

                if let Some(ref content) = record.content_text {
                    if !content.trim().is_empty() {
                        doc_chunks.entry(base_path).or_default().push(content.clone());
                    }
                }
            }
        }

        let mut join_set = tokio::task::JoinSet::new();
        for base_path in &sources {
            if let Some(chunks) = doc_chunks.get(base_path) {
                let combined_text = chunks.join("\n\n");
                let doc_prompt = format!(
                    "Jesteś ekspertem analizy dokumentów. Przeanalizuj poniższe fragmenty z dokumentu '{}' i wypisz w języku polskim wyłącznie konkretne fakty, dane i informacje bezpośrednio powiązane z zapytaniem: '{}'. Pisz zwięźle, w punktach. Jeśli dokument nie zawiera żadnych informacji na ten temat, odpowiedz wyłącznie 'Brak danych.'\n\nFragmenty:\n{}\n\nFakty:",
                    base_path, clean_query, combined_text
                );

                let req_body = serde_json::json!({
                    "model": model.clone(),
                    "prompt": doc_prompt,
                    "stream": false
                });

                let client_clone = client.clone();
                let base_path_clone = base_path.clone();

                join_set.spawn(async move {
                    let resp_res = client_clone.post("http://localhost:11434/api/generate")
                        .json(&req_body)
                        .send()
                        .await;

                    let mut extracted = None;
                    if let Ok(resp) = resp_res {
                        if resp.status().is_success() {
                            if let Ok(resp_json) = resp.json::<serde_json::Value>().await {
                                if let Some(ans) = resp_json.get("response").and_then(|v| v.as_str()) {
                                    let trimmed = ans.trim();
                                    if !trimmed.is_empty() && trimmed != "Brak danych." {
                                        extracted = Some(trimmed.to_string());
                                    }
                                }
                            }
                        }
                    }
                    (base_path_clone, extracted)
                });
            }
        }

        let mut results = std::collections::HashMap::new();
        while let Some(res) = join_set.join_next().await {
            if let Ok((path, Some(text))) = res {
                results.insert(path, text);
            }
        }

        for base_path in &sources {
            if let Some(fact_sheet) = results.get(base_path) {
                context_text.push_str(&format!(
                    "--- Wyodrębnione fakty z pliku: {}\n{}\n\n",
                    base_path, fact_sheet
                ));
            }
        }

        // If SPD-RAG extracted no facts, fallback to raw chunks
        if context_text.trim().is_empty() {
            tracing::warn!("SPD-RAG extracted no facts. Falling back to raw chunks.");
            for id in &selected_ids {
                if let Some((record, score)) = record_map.get(id) {
                    let base_path = if let Some(idx) = record.path.find("#chunk_") {
                        record.path[..idx].to_string()
                    } else {
                        record.path.clone()
                    };

                    if let Some(ref content) = record.content_text {
                        if !content.trim().is_empty() {
                            context_text.push_str(&format!(
                                "--- Plik: {} (Fragment, Dopasowanie: {:.0}%)\n{}\n\n",
                                base_path, score * 100.0, content
                            ));
                        }
                    }
                }
            }
        }
    } else {
        // Fallback: traditional raw chunk concatenation
        for id in &selected_ids {
            if let Some((record, score)) = record_map.get(id) {
                let base_path = if let Some(idx) = record.path.find("#chunk_") {
                    record.path[..idx].to_string()
                } else {
                    record.path.clone()
                };

                if let Some(ref content) = record.content_text {
                    if !content.trim().is_empty() {
                        context_text.push_str(&format!(
                            "--- Plik: {} (Fragment, Dopasowanie: {:.0}%)\n{}\n\n",
                            base_path, score * 100.0, content
                        ));
                    }
                }
            }
        }
    }

    // Fetch matched resources from MCP servers
    let mcp_resources = state.mcp_manager.fetch_matching_resources(&clean_query).await;
    for (server_name, uri, content) in mcp_resources {
        if !content.trim().is_empty() {
            context_text.push_str(&format!(
                "--- MCP Resource: {} (Server: {})\n{}\n\n",
                uri, server_name, content
            ));
            if !seen_sources.contains(&uri) {
                seen_sources.insert(uri.clone());
                sources.push(uri);
            }
        }
    }
    
    if sources.is_empty() {
        return Ok(Json(RagResponse {
            answer: "Brak odpowiednich dokumentów w bazie wiedzy CADA do wygenerowania odpowiedzi.".to_string(),
            sources: vec![],
        }).into_response());
    }
    
    let client = reqwest::Client::new();
    let model = select_ollama_model(&client, &settings.target_model).await;
    
    let prompt = format!(
        "Jesteś CADA, inteligentnym asystentem kontekstowym. Odpowiedz krótko i konkretnie w języku polskim na pytanie użytkownika na podstawie podanego poniżej kontekstu z jego plików. Jeśli kontekst nie zawiera odpowiedzi, poinformuj o tym.\n\nKontekst:\n{}\nPytanie: {}\n\nOdpowiedź:",
        context_text, clean_query
    );
    
    let req_body = serde_json::json!({
        "model": model,
        "prompt": prompt,
        "stream": true
    });

    let (response_stream, status_code) = match client.post("http://localhost:11434/api/generate")
        .json(&req_body)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let mut stream = resp.bytes_stream();
            let mut buffer = Vec::new();
            let sources_clone = sources.clone();

            let out_stream = async_stream::try_stream! {
                // Yield sources first
                let sources_val = serde_json::json!({
                    "type": "sources",
                    "sources": sources_clone
                });
                yield format!("{}\n", sources_val);

                while let Some(chunk_res) = stream.next().await {
                    let chunk = chunk_res.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
                    buffer.extend_from_slice(&chunk);
                    
                    while let Some(pos) = buffer.iter().position(|&b| b == b'\n') {
                        let line_bytes: Vec<u8> = buffer.drain(..=pos).collect();
                        if let Ok(line_str) = String::from_utf8(line_bytes) {
                            if let Ok(json_val) = serde_json::from_str::<serde_json::Value>(&line_str) {
                                if let Some(text) = json_val.get("response").and_then(|v| v.as_str()) {
                                    let token_val = serde_json::json!({
                                        "type": "token",
                                        "text": text
                                    });
                                    yield format!("{}\n", token_val);
                                }
                            }
                        }
                    }
                }
            };
            (axum::body::Body::from_stream(out_stream.map(|item: Result<String, std::io::Error>| {
                item.map(axum::body::Bytes::from)
            })), axum::http::StatusCode::OK)
        }
        _ => {
            let sources_clone = sources.clone();
            let model_name = model.clone();
            let out_stream = async_stream::try_stream! {
                // Yield sources first
                let sources_val = serde_json::json!({
                    "type": "sources",
                    "sources": sources_clone
                });
                yield format!("{}\n", sources_val);

                let mut fallback_ans = format!(
                    "Błąd połączenia z lokalnym LLM do syntezy RAG (model '{}').\nZnaleziono jednak powiązane dokumenty:\n",
                    model_name
                );
                for src in &sources_clone {
                    fallback_ans.push_str(&format!("- {}\n", src));
                }
                fallback_ans.push_str("\nZainstaluj model tekstowy w Ollama, aby włączyć pełną syntezę odpowiedzi.");
                
                let token_val = serde_json::json!({
                    "type": "token",
                    "text": fallback_ans
                });
                yield format!("{}\n", token_val);
            };
            (axum::body::Body::from_stream(out_stream.map(|item: Result<String, std::io::Error>| {
                item.map(axum::body::Bytes::from)
            })), axum::http::StatusCode::OK)
        }
    };

    let response = axum::response::Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "application/x-ndjson")
        .header(axum::http::header::CACHE_CONTROL, "no-cache")
        .header(axum::http::header::CONNECTION, "keep-alive")
        .status(status_code)
        .body(response_stream)
        .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(response)
}

fn stream_cached_qa_answer(qa_path: String, answer: String) -> (axum::body::Body, axum::http::StatusCode) {
    let parent_path = if let Some(idx) = qa_path.find("#qa_") {
        qa_path[..idx].to_string()
    } else {
        qa_path.clone()
    };

    let out_stream = async_stream::try_stream! {
        let sources_val = serde_json::json!({
            "type": "sources",
            "sources": vec![parent_path]
        });
        yield format!("{}\n", sources_val);

        let words: Vec<&str> = answer.split_inclusive(char::is_whitespace).collect();
        for word in words {
            let token_val = serde_json::json!({
                "type": "token",
                "text": word
            });
            yield format!("{}\n", token_val);
            tokio::time::sleep(tokio::time::Duration::from_millis(15)).await;
        }
    };

    (axum::body::Body::from_stream(out_stream.map(|item: Result<String, std::io::Error>| {
        item.map(axum::body::Bytes::from)
    })), axum::http::StatusCode::OK)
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

async fn handle_open_file(
    Json(payload): Json<OpenRequest>,
) -> Result<axum::http::StatusCode, axum::http::StatusCode> {
    tracing::info!("Requested to open file: '{}'", payload.path);
    
    let win_path = if payload.path.starts_with('\\') {
        format!("X:{}", payload.path)
    } else {
        payload.path.clone()
    };
    
    match open::that(&win_path) {
        Ok(_) => {
            tracing::info!("Successfully opened file: '{}'", win_path);
            Ok(axum::http::StatusCode::OK)
        }
        Err(e) => {
            tracing::error!("Failed to open file '{}': {:?}", win_path, e);
            Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn handle_recommendations(
    State(state): State<ApiState>,
) -> Json<RecommendationsResponse> {
    let mut list = Vec::new();
    if let Some((path, score, _ts)) = state.recommend_engine.get_last_recommended() {
        let name = Path::new(&path)
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or(&path)
            .to_string();
            
        list.push(RecommendationItem {
            path,
            name,
            score,
        });
    }
    Json(RecommendationsResponse {
        recommendations: list,
    })
}

async fn handle_get_settings(
    State(state): State<ApiState>,
) -> Json<crate::settings::AppSettings> {
    Json(state.settings_manager.get())
}

async fn handle_post_settings(
    State(state): State<ApiState>,
    Json(payload): Json<crate::settings::AppSettings>,
) -> Result<axum::http::StatusCode, axum::http::StatusCode> {
    match state.settings_manager.update(payload) {
        Ok(_) => {
            let mcp = state.mcp_manager.clone();
            tokio::spawn(async move {
                if let Err(e) = mcp.sync_with_settings().await {
                    tracing::error!("Failed to sync MCP servers after settings update: {}", e);
                }
            });
            Ok(axum::http::StatusCode::OK)
        }
        Err(e) => {
            tracing::error!("Failed to update settings: {:?}", e);
            Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn handle_shutdown() -> axum::http::StatusCode {
    tracing::info!("Shutdown requested via API endpoint...");
    #[cfg(target_os = "windows")]
    {
        tracing::info!("Stopping VFS virtual drive...");
        crate::fs::winfsp::RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    
    // Spawn a thread to exit after a short delay so the HTTP response returns first
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(300));
        tracing::info!("Stopping daemon process.");
        std::process::exit(0);
    });
    
    axum::http::StatusCode::OK
}

#[derive(Deserialize)]
pub struct ThumbnailParams {
    pub path: String,
}

async fn handle_thumbnail(
    State(state): State<ApiState>,
    axum::extract::Query(params): axum::extract::Query<ThumbnailParams>,
) -> Result<impl axum::response::IntoResponse, axum::http::StatusCode> {
    tracing::info!("Received thumbnail request for path: '{}'", params.path);
    let storage_dir = state.db.storage_dir().join("files");
    let clean_path = params.path.trim_start_matches('\\');
    let physical_path = storage_dir.join(clean_path);
    tracing::info!("Resolved physical path for thumbnail: '{:?}'", physical_path);

    if !physical_path.exists() || !physical_path.is_file() {
        tracing::warn!("Thumbnail file not found at: '{:?}'", physical_path);
        return Err(axum::http::StatusCode::NOT_FOUND);
    }

    tracing::info!("Decoding and resizing thumbnail...");
    let img = match tokio::task::spawn_blocking(move || {
        image::io::Reader::open(&physical_path)
            .map_err(|e| e.to_string())
            .and_then(|r| r.with_guessed_format().map_err(|e| e.to_string()))
            .and_then(|r| r.decode().map_err(|e| e.to_string()))
            .map(|img| {
                img.resize(160, 160, image::imageops::FilterType::Triangle)
            })
    }).await {
        Ok(Ok(img)) => {
            tracing::info!("Successfully decoded and resized image.");
            img
        }
        Ok(Err(e)) => {
            tracing::error!("Failed to decode image: {}", e);
            return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        }
        Err(e) => {
            tracing::error!("spawn_blocking JoinError: {:?}", e);
            return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    let mut buffer = std::io::Cursor::new(Vec::new());
    if let Err(e) = img.write_to(&mut buffer, image::ImageFormat::Jpeg) {
        tracing::error!("Failed to encode thumbnail to jpeg: {:?}", e);
        return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    }

    let bytes = buffer.into_inner();

    let response = axum::response::Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "image/jpeg")
        .header(axum::http::header::CACHE_CONTROL, "public, max-age=86400")
        .body(axum::body::Body::from(bytes))
        .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(response)
}

async fn handle_mcp_status(
    State(state): State<ApiState>,
) -> Json<Vec<serde_json::Value>> {
    Json(state.mcp_manager.get_status_details().await)
}

#[derive(Deserialize)]
pub struct CallToolRequest {
    pub server_name: String,
    pub tool_name: String,
    pub arguments: serde_json::Value,
}

async fn handle_mcp_call_tool(
    State(state): State<ApiState>,
    Json(payload): Json<CallToolRequest>,
) -> Result<Json<serde_json::Value>, (axum::http::StatusCode, String)> {
    match state.mcp_manager.call_tool(
        &payload.server_name,
        &payload.tool_name,
        payload.arguments,
    ).await {
        Ok(res) => Ok(Json(res)),
        Err(e) => Err((axum::http::StatusCode::INTERNAL_SERVER_ERROR, e)),
    }
}

#[derive(Deserialize)]
struct PullModelRequest {
    name: String,
}

async fn handle_pull_model(
    Json(payload): Json<PullModelRequest>,
) -> Result<impl axum::response::IntoResponse, axum::http::StatusCode> {
    let client = reqwest::Client::new();
    let req_body = serde_json::json!({
        "name": payload.name,
        "stream": true
    });
    
    let resp = client.post("http://localhost:11434/api/pull")
        .json(&req_body)
        .send()
        .await
        .map_err(|e| {
            tracing::error!("Failed to request model pull from Ollama: {:?}", e);
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        })?;
        
    if !resp.status().is_success() {
        return Err(axum::http::StatusCode::BAD_REQUEST);
    }
    
    let stream = resp.bytes_stream();
    let body = axum::body::Body::from_stream(stream);
    
    Ok(axum::response::Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "application/x-ndjson")
        .body(body)
        .unwrap())
}

#[derive(Deserialize)]
struct SaveNoteRequest {
    content: String,
}

async fn handle_save_note(
    State(state): State<ApiState>,
    Json(payload): Json<SaveNoteRequest>,
) -> Result<impl axum::response::IntoResponse, axum::http::StatusCode> {
    use std::fs;
    use std::time::SystemTime;

    let storage_files_dir = state.db.storage_dir().join("files");
    let notes_dir = storage_files_dir.join("Notatki");
    
    if let Err(e) = fs::create_dir_all(&notes_dir) {
        tracing::error!("Failed to create notes directory: {:?}", e);
        return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    }
    
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
        
    let note_path = notes_dir.join(format!("odpowiedz_rag_{}.md", now));
    let note_content = format!(
        "# Odpowiedź RAG CADA (Timestamp: {})\n\n{}\n",
        now,
        payload.content
    );
    
    if let Err(e) = fs::write(&note_path, note_content) {
        tracing::error!("Failed to write note file: {:?}", e);
        return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    }
    
    let rel_path = format!("Notatki\\odpowiedz_rag_{}.md", now);
    let _ = state.db.log_interaction(&rel_path, "CREATE", Some("Zapisano odpowiedź RAG jako notatkę"), None);

    Ok(Json(serde_json::json!({
        "success": true,
        "path": note_path.to_string_lossy().to_string()
    })))
}

#[derive(Serialize)]
pub struct VirtualFoldersResponse {
    pub folders: Vec<String>,
}

async fn handle_virtual_folders(
    State(state): State<ApiState>,
) -> Json<VirtualFoldersResponse> {
    let folders = state.db.get_all_unique_tags().unwrap_or_default();
    Json(VirtualFoldersResponse { folders })
}

async fn handle_virtual_folder_files(
    State(state): State<ApiState>,
    axum::extract::Path(tag): axum::extract::Path<String>,
) -> Json<Vec<crate::db::FileRecord>> {
    let files = if tag == "Inbox" || tag == "" {
        state.db.get_untagged_files().unwrap_or_default()
    } else {
        state.db.get_files_by_tag(&tag).unwrap_or_default()
    };
    Json(files)
}

#[derive(Serialize)]
pub struct GraphNode {
    pub id: String,
    pub label: String,
    pub group: String,
}

#[derive(Serialize)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
}

#[derive(Serialize)]
pub struct KnowledgeGraphResponse {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

async fn handle_knowledge_graph(
    State(state): State<ApiState>,
) -> Json<KnowledgeGraphResponse> {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut tags_set = std::collections::HashSet::new();

    if let Ok(files) = state.db.get_all_files() {
        for file in files {
            if file.path.contains("#chunk_") {
                continue;
            }

            let id_str = format!("file_{}", file.id);
            let label = file.virtual_name.unwrap_or_else(|| {
                std::path::Path::new(&file.path).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
            });

            nodes.push(GraphNode {
                id: id_str.clone(),
                label,
                group: "file".to_string(),
            });

            if let Some(tags_str) = file.tags {
                for tag in tags_str.split(',') {
                    let trimmed = tag.trim();
                    if !trimmed.is_empty() {
                        tags_set.insert(trimmed.to_string());
                        edges.push(GraphEdge {
                            from: id_str.clone(),
                            to: format!("tag_{}", trimmed),
                        });
                    }
                }
            }
        }
    }

    for tag in tags_set {
        nodes.push(GraphNode {
            id: format!("tag_{}", tag),
            label: tag,
            group: "tag".to_string(),
        });
    }

    Json(KnowledgeGraphResponse { nodes, edges })
}

#[derive(Deserialize)]
pub struct VoiceSearchRequest {
    pub audio_base64: String,
}

#[derive(Serialize)]
pub struct VoiceSearchResponse {
    pub text: String,
}

async fn handle_voice_search(
    Json(payload): Json<VoiceSearchRequest>,
) -> Result<Json<VoiceSearchResponse>, axum::http::StatusCode> {
    use base64::Engine;
    
    let base64_str = if payload.audio_base64.contains(',') {
        payload.audio_base64.split(',').nth(1).unwrap_or(&payload.audio_base64)
    } else {
        &payload.audio_base64
    };

    let bytes = match base64::engine::general_purpose::STANDARD.decode(base64_str) {
        Ok(b) => b,
        Err(e) => {
            tracing::error!("Failed to decode base64 audio: {:?}", e);
            return Err(axum::http::StatusCode::BAD_REQUEST);
        }
    };

    let temp_dir = std::env::temp_dir();
    let temp_file = temp_dir.join(format!("voice_search_{}.webm", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()));
    
    if let Err(e) = std::fs::write(&temp_file, bytes) {
        tracing::error!("Failed to write temp audio file: {:?}", e);
        return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    }

    let transcribed = match crate::audio::transcribe_audio(&temp_file).await {
        Ok(text) => text,
        Err(e) => {
            tracing::error!("Failed to transcribe audio: {:?}", e);
            let _ = std::fs::remove_file(&temp_file);
            return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    let _ = std::fs::remove_file(&temp_file);

    Ok(Json(VoiceSearchResponse { text: transcribed }))
}

#[derive(serde::Deserialize)]
pub struct AgentProposeRequest {
    pub query: String,
}

#[derive(serde::Serialize, serde::Deserialize, Debug)]
pub struct AgentAction {
    pub action: String, // "rename", "delete", "tag"
    pub id: i64,
    pub old_name: Option<String>,
    pub new_name: Option<String>,
    pub new_tag: Option<String>,
}

#[derive(serde::Serialize)]
pub struct AgentProposeResponse {
    pub actions: Vec<AgentAction>,
}

async fn handle_agent_propose(
    State(state): State<ApiState>,
    Json(payload): Json<AgentProposeRequest>,
) -> Result<Json<AgentProposeResponse>, axum::http::StatusCode> {
    let clean_query = payload.query.replace("/agent", "").trim().to_string();
    
    // Use FTS to find relevant files
    let fts_results = state.db.search_fts(&clean_query, 50).unwrap_or_default();
    
    let mut files_list = String::new();
    let mut count = 0;
    for &(id, _) in &fts_results {
        if count >= 30 { break; }
        if let Ok(Some(record)) = state.db.get_by_id(id as i64) {
            let name = record.virtual_name.clone().unwrap_or_else(|| std::path::Path::new(&record.path).file_name().unwrap_or_default().to_string_lossy().to_string());
            let tags = record.tags.unwrap_or_else(|| "brak".to_string());
            files_list.push_str(&format!("ID: {}, Nazwa: {}, Tagi: {}\n", id, name, tags));
            count += 1;
        }
    }
    
    let prompt = format!(
        "Jesteś inteligentnym agentem systemu plików CADA. Użytkownik prosi o: '{}'.\n\
         Oto dostępne pliki (ID, Nazwa, Tagi):\n{}\n\
         Wygeneruj listę operacji na plikach, w czystym formacie JSON.\n\
         Zwróć DOKŁADNIE strukturę JSON zawierającą tablicę obiektów. Dopuszczalne akcje to 'rename', 'delete', 'tag'.\n\
         Przykład odpowiedzi:\n\
         [\n\
           {{\"action\": \"rename\", \"id\": 123, \"old_name\": \"stara_nazwa.txt\", \"new_name\": \"nowa_nazwa.txt\"}},\n\
           {{\"action\": \"delete\", \"id\": 456, \"old_name\": \"do_usuniecia.pdf\"}},\n\
           {{\"action\": \"tag\", \"id\": 789, \"old_name\": \"plik.jpg\", \"new_tag\": \"Faktury\"}}\n\
         ]\n\
         Zwróć TYLKO i WYŁĄCZNIE czysty kod JSON, żadnych wstępów, powitań ani bloków ```json.",
        clean_query, files_list
    );

    let client = reqwest::Client::new();
    let settings = state.settings_manager.get();
    let req_body = serde_json::json!({
        "model": settings.target_model,
        "prompt": prompt,
        "stream": false,
        "format": "json"
    });

    let resp = match client.post("http://localhost:11434/api/generate").json(&req_body).send().await {
        Ok(r) => r,
        Err(_) => return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR),
    };
    
    if let Ok(resp_json) = resp.json::<serde_json::Value>().await {
        if let Some(ans) = resp_json.get("response").and_then(|v| v.as_str()) {
            if let Ok(actions) = serde_json::from_str::<Vec<AgentAction>>(ans) {
                return Ok(Json(AgentProposeResponse { actions }));
            }
        }
    }
    
    Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
}

#[derive(serde::Deserialize)]
pub struct AgentExecuteRequest {
    pub actions: Vec<AgentAction>,
}

async fn handle_agent_execute(
    State(state): State<ApiState>,
    Json(payload): Json<AgentExecuteRequest>,
) -> Result<axum::http::StatusCode, axum::http::StatusCode> {
    for action in payload.actions {
        if let Ok(Some(record)) = state.db.get_by_id(action.id) {
            match action.action.as_str() {
                "rename" => {
                    if let Some(new_name) = action.new_name {
                        let _ = state.db.update_virtual_name(action.id, &new_name);
                    }
                }
                "delete" => {
                    let _ = std::fs::remove_file(&record.path);
                    let _ = state.db.delete_by_id(action.id);
                }
                "tag" => {
                    if let Some(new_tag) = action.new_tag {
                        // Keep old tags and add new one
                        let old_tags = record.tags.unwrap_or_default();
                        let final_tags = if old_tags.is_empty() {
                            new_tag
                        } else {
                            format!("{}, {}", old_tags, new_tag)
                        };
                        let _ = state.db.update_tags(action.id, &final_tags);
                    }
                }
                _ => {}
            }
        }
    }
    Ok(axum::http::StatusCode::OK)
}

pub async fn start_api_server(state: ApiState, port: u16) {
    let cors = tower_http::cors::CorsLayer::new()
        .allow_origin(tower_http::cors::Any)
        .allow_headers(tower_http::cors::Any)
        .allow_methods(tower_http::cors::Any);

    let app = Router::new()
        .route("/status", get(handle_status))
        .route("/search", post(handle_search))
        .route("/interactions", get(handle_interactions))
        .route("/profile", get(handle_profile))
        .route("/api/settings", get(handle_get_settings).post(handle_post_settings))
        .route("/api/spotlight/query", post(handle_rag_query))
        .route("/api/open", post(handle_open_file))
        .route("/api/recommendations", get(handle_recommendations))
        .route("/api/shutdown", post(handle_shutdown))
        .route("/api/check_ollama", get(handle_check_ollama))
        .route("/api/thumbnail", get(handle_thumbnail))
        .route("/api/mcp/status", get(handle_mcp_status))
        .route("/api/mcp/call_tool", post(handle_mcp_call_tool))
        .route("/api/pull_model", post(handle_pull_model))
        .route("/api/save_note", post(handle_save_note))
        .route("/api/virtual_folders", get(handle_virtual_folders))
        .route("/api/folder_files/:tag", get(handle_virtual_folder_files))
        .route("/api/knowledge_graph", get(handle_knowledge_graph))
        .route("/api/voice_search", post(handle_voice_search))
        .route("/api/agent_propose", post(handle_agent_propose))
        .route("/api/agent_execute", post(handle_agent_execute))
        .layer(cors)
        .with_state(state);

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    tracing::info!("API Server listening on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
