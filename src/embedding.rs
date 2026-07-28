use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{info, error, warn};

#[derive(Serialize)]
struct EmbeddingRequest {
    model: String,
    prompt: String,
}

#[derive(Deserialize)]
struct EmbeddingResponse {
    embedding: Vec<f32>,
}

pub struct OllamaEmbedder {
    client: reqwest::Client,
    model: String,
    url: String,
}

impl OllamaEmbedder {
    pub fn new(model: String) -> Self {
        Self {
            client: reqwest::Client::new(),
            model,
            url: "http://localhost:11434/api/embeddings".to_string(),
        }
    }

    pub async fn generate_embedding(&self, text: &str) -> Result<Vec<f32>, Box<dyn std::error::Error + Send + Sync>> {
        let req = EmbeddingRequest {
            model: self.model.clone(),
            prompt: text.to_string(),
        };

        let resp = self.client.post(&self.url)
            .json(&req)
            .send()
            .await?;

        if !resp.status().is_success() {
            let err_text = resp.text().await?;
            return Err(format!("Ollama API error: {}", err_text).into());
        }

        let body: EmbeddingResponse = resp.json().await?;
        Ok(body.embedding)
    }
}

pub fn start_indexing_worker(
    db: Arc<crate::db::Database>,
    embedder: Arc<OllamaEmbedder>,
    clip_embedder: Arc<crate::clip_model::ClipEmbedder>,
    storage_dir: std::path::PathBuf,
    settings_manager: Arc<crate::settings::SettingsManager>,
    mut rx: mpsc::Receiver<String>,
) {
    tokio::spawn(async move {
        info!("Indexing background worker started.");
        while let Some(rel_path) = rx.recv().await {
            info!("Received file for indexing: {}", rel_path);
            
            // Wait 500ms to allow file system flushes to complete
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
            
            // Read file content
            let physical_path = storage_dir.join(rel_path.trim_start_matches('\\'));
            
            let extension = physical_path.extension().and_then(|ext| ext.to_str()).unwrap_or("").to_lowercase();
            let is_image = matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "webp" | "bmp");
            
            if is_image {
                info!("Generating CLIP image embedding for image file: {:?}", physical_path);
                
                let _ = db.delete_chunks(&rel_path);

                match clip_embedder.get_image_embedding(&physical_path) {
                    Ok(vec) => {
                        if let Ok(Some(record)) = db.get(&rel_path) {
                            if let Err(e) = db.add_vector(record.id as u64, &vec) {
                                error!("Failed to save image vector to Turbovec index for {}: {}", rel_path, e);
                            } else {
                                info!("Saved image embedding for file {} (id={})", rel_path, record.id);
                            }
                        } else {
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs();
                            let record = crate::db::FileRecord {
                                id: 0,
                                path: rel_path.clone(),
                                size: match std::fs::metadata(&physical_path) {
                                    Ok(m) => m.len(),
                                    Err(_) => 0,
                                },
                                modified_at: now,
                                is_dir: false,
                                content_text: None,
                                tags: None,
                                virtual_name: None,
                            };
                            match db.insert_or_update(&record) {
                                Ok(db_id) => {
                                    if let Err(e) = db.add_vector(db_id as u64, &vec) {
                                        error!("Failed to save image vector to Turbovec index for new record {}: {}", rel_path, e);
                                    } else {
                                        info!("Created record and saved image embedding for file {} (id={})", rel_path, db_id);
                                    }
                                }
                                Err(e) => {
                                    error!("Failed to insert file record for image {}: {}", rel_path, e);
                                }
                            }
                        }
                    }
                    Err(e) => {
                        error!("Failed to generate image embedding for {}: {}", rel_path, e);
                    }
                }

                // OCR text extraction for image
                match run_image_ocr(&physical_path).await {
                    Ok(ocr_text) => {
                        let trimmed = ocr_text.trim();
                        if !trimmed.is_empty() {
                            info!("OCR extracted {} characters from image {:?}", trimmed.len(), physical_path);
                            
                            if let Ok(Some(mut record)) = db.get(&rel_path) {
                                record.content_text = Some(trimmed.to_string());
                                
                                let settings = settings_manager.get();
                                let client = reqwest::Client::new();
                                let model = select_ollama_model(&client, &settings.target_model).await;
                                let tags = get_tags_for_text(trimmed, &model).await;
                                record.tags = tags;
                                
                                if let Err(e) = db.insert_or_update(&record) {
                                    error!("Failed to update image record with OCR text: {}", e);
                                }
                            }

                            let chunks = if trimmed.len() > 1500 {
                                chunk_text(trimmed, 1200, 200)
                            } else {
                                vec![trimmed.to_string()]
                            };

                            for (idx, chunk) in chunks.iter().enumerate() {
                                let chunk_path = format!("{}#chunk_{}", rel_path, idx);
                                let now = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .as_secs();

                                let chunk_record = crate::db::FileRecord {
                                    id: 0,
                                    path: chunk_path.clone(),
                                    size: chunk.len() as u64,
                                    modified_at: now,
                                    is_dir: false,
                                    content_text: Some(chunk.clone()),
                                    tags: None,
                                    virtual_name: None,
                                };

                                match db.insert_or_update(&chunk_record) {
                                    Ok(chunk_db_id) => {
                                        match embedder.generate_embedding(chunk).await {
                                            Ok(vec) => {
                                                if let Err(e) = db.add_vector(chunk_db_id as u64, &vec) {
                                                    error!("Failed to save vector to Turbovec index for image chunk {}: {}", chunk_path, e);
                                                } else {
                                                    info!("Saved text embedding for image chunk {} (id={})", chunk_path, chunk_db_id);
                                                }
                                            }
                                            Err(e) => {
                                                error!("Failed to generate embedding for image chunk {}: {}", chunk_path, e);
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        error!("Failed to save image chunk record: {}", e);
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        warn!("OCR failed for image {:?}: {:?}", physical_path, e);
                    }
                }

                continue;
            }

            let file_data = match tokio::fs::read(&physical_path).await {
                Ok(data) => data,
                Err(e) => {
                    error!("Failed to read file for indexing at {:?}: {}", physical_path, e);
                    continue;
                }
            };

            // Convert file content to text (handling PDFs specially)
            let extension = physical_path.extension().and_then(|ext| ext.to_str()).unwrap_or("").to_lowercase();
            let text_content = if extension == "pdf" {
                info!("Extracting text from PDF file: {:?}", physical_path);
                match pdf_extract::extract_text_from_mem(&file_data) {
                    Ok(text) => {
                        let trimmed = text.trim();
                        if trimmed.len() < 100 {
                            info!("Extracted text from PDF is very short ({} chars). Running native PDF OCR fallback...", trimmed.len());
                            match run_pdf_ocr(&physical_path).await {
                                Ok(ocr_text) => {
                                    info!("OCR successfully extracted {} characters from PDF {:?}", ocr_text.len(), physical_path);
                                    ocr_text
                                }
                                Err(e) => {
                                    warn!("Native PDF OCR failed: {}. Using original short text.", e);
                                    text
                                }
                            }
                        } else {
                            text
                        }
                    }
                    Err(e) => {
                        error!("Failed to extract text from PDF {:?}: {}. Attempting native PDF OCR...", physical_path, e);
                        match run_pdf_ocr(&physical_path).await {
                            Ok(ocr_text) => {
                                info!("OCR successfully extracted {} characters from PDF {:?}", ocr_text.len(), physical_path);
                                ocr_text
                            }
                            Err(ocr_err) => {
                                error!("Native PDF OCR also failed: {}. Skipping file.", ocr_err);
                                continue;
                            }
                        }
                    }
                }
            } else if extension == "docx" {
                info!("Extracting text from DOCX file: {:?}", physical_path);
                match crate::office::extract_docx_text(&physical_path) {
                    Ok(text) => text,
                    Err(e) => {
                        error!("Failed to extract text from DOCX {:?}: {}", physical_path, e);
                        continue;
                    }
                }
            } else if extension == "xlsx" {
                info!("Extracting text from XLSX file: {:?}", physical_path);
                match crate::office::extract_xlsx_text(&physical_path) {
                    Ok(text) => text,
                    Err(e) => {
                        error!("Failed to extract text from XLSX {:?}: {}", physical_path, e);
                        continue;
                    }
                }
            } else if extension == "pptx" {
                info!("Extracting text from PPTX file: {:?}", physical_path);
                match crate::office::extract_pptx_text(&physical_path) {
                    Ok(text) => text,
                    Err(e) => {
                        error!("Failed to extract text from PPTX {:?}: {}", physical_path, e);
                        continue;
                    }
                }
            } else if matches!(extension.as_str(), "mp3" | "wav" | "m4a" | "ogg" | "flac") {
                info!("Transcribing audio file using Whisper: {:?}", physical_path);
                match crate::audio::transcribe_audio(&physical_path).await {
                    Ok(text) => text,
                    Err(e) => {
                        error!("Failed to transcribe audio {:?}: {}", physical_path, e);
                        continue;
                    }
                }
            } else {
                match String::from_utf8(file_data) {
                    Ok(text) => text,
                    Err(_) => {
                        warn!("File {} is not valid UTF-8, skipping semantic indexing", rel_path);
                        continue;
                    }
                }
            };

            if text_content.trim().is_empty() {
                info!("File {} is empty, skipping embedding", rel_path);
                continue;
            }

            // Retrieve tags from Ollama
            let settings = settings_manager.get();
            let client = reqwest::Client::new();
            let model = select_ollama_model(&client, &settings.target_model).await;
            let tags = get_tags_for_text(&text_content, &model).await;
            if let Some(ref t) = tags {
                info!("Automatically assigned tags for '{}': {}", rel_path, t);
            } else {
                info!("No tags assigned for '{}'", rel_path);
            }

            let mut virtual_name = None;
            if settings.smart_rename_enabled {
                if let Ok(Some(record)) = db.get(&rel_path) {
                    if record.virtual_name.is_none() {
                        let extension = std::path::Path::new(&rel_path)
                            .extension()
                            .and_then(|s| s.to_str())
                            .unwrap_or("");
                        virtual_name = get_smart_filename_for_text(&text_content, extension, &model).await;
                        if let Some(ref vn) = virtual_name {
                            info!("Automatically assigned virtual name for '{}': {}", rel_path, vn);
                        }
                    } else {
                        virtual_name = record.virtual_name.clone();
                    }
                }
            }

            // Clean up any previously stored chunks and QA cache for this path to avoid stale database records
            let _ = db.delete_chunks(&rel_path);
            let _ = db.delete_qa(&rel_path);

            // Chunk the text if it exceeds 1500 characters
            let chunks = if text_content.len() > 1500 {
                chunk_text(&text_content, 1200, 200)
            } else {
                vec![text_content.clone()]
            };

            // Update parent file record with extracted text (used by VFS and as full reference) and tags
            if let Ok(Some(mut record)) = db.get(&rel_path) {
                record.content_text = Some(text_content.clone());
                record.tags = tags.clone();
                if settings.smart_rename_enabled && virtual_name.is_some() {
                    record.virtual_name = virtual_name.clone();
                }
                if let Err(e) = db.insert_or_update(&record) {
                    error!("Failed to update SQLite database for main file {}: {}", rel_path, e);
                }
            }

            if chunks.len() == 1 {
                // Single chunk: save embedding vector directly to parent file record
                if let Ok(Some(record)) = db.get(&rel_path) {
                    match embedder.generate_embedding(&chunks[0]).await {
                        Ok(vec) => {
                            if let Err(e) = db.add_vector(record.id as u64, &vec) {
                                error!("Failed to save vector to Turbovec index for {}: {}", rel_path, e);
                            } else {
                                info!("Saved embedding for single-chunk file {} (id={})", rel_path, record.id);
                            }
                        }
                        Err(e) => {
                            error!("Failed to generate embedding for {}: {}", rel_path, e);
                        }
                    }
                }
            } else {
                // Multi chunk: save each chunk as a separate path like rel_path#chunk_idx
                info!("Splitting file {} into {} chunks for semantic indexing", rel_path, chunks.len());
                for (idx, chunk) in chunks.iter().enumerate() {
                    let chunk_path = format!("{}#chunk_{}", rel_path, idx);
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();

                    let chunk_record = crate::db::FileRecord {
                        id: 0,
                        path: chunk_path.clone(),
                        size: chunk.len() as u64,
                        modified_at: now,
                        is_dir: false,
                        content_text: Some(chunk.clone()),
                        tags: None, // Chunks don't need tags
                        virtual_name: None,
                    };

                    match db.insert_or_update(&chunk_record) {
                        Ok(chunk_db_id) => {
                            match embedder.generate_embedding(chunk).await {
                                Ok(vec) => {
                                    if let Err(e) = db.add_vector(chunk_db_id as u64, &vec) {
                                        error!("Failed to save vector to Turbovec index for chunk {}: {}", chunk_path, e);
                                    } else {
                                        info!("Saved embedding for chunk {} (id={})", chunk_path, chunk_db_id);
                                    }
                                }
                                Err(e) => {
                                    error!("Failed to generate embedding for chunk {}: {}", chunk_path, e);
                                }
                            }
                        }
                        Err(e) => {
                            error!("Failed to save chunk database record for chunk {}: {}", chunk_path, e);
                        }
                    }
                }
            }

            // Generate QA cache if enabled
            if settings.qa_cache_enabled {
                let db_qa = db.clone();
                let embedder_qa = embedder.clone();
                let text_qa = text_content.clone();
                let rel_path_qa = rel_path.clone();
                let model_qa = model.clone();
                tokio::spawn(async move {
                    generate_qa_cache_for_file(db_qa, embedder_qa, &text_qa, &rel_path_qa, &model_qa).await;
                });
            }
        }
        info!("Indexing background worker stopped.");
    });
}

async fn get_tags_for_text(text: &str, model: &str) -> Option<String> {
    let client = reqwest::Client::new();
    let preview = if text.len() > 2000 {
        &text[..2000]
    } else {
        text
    };

    let prompt = format!(
        "Jesteś modułem kategoryzacji CADA. Przeanalizuj poniższy dokument i przypisz mu maksymalnie 3 jednowyrazowe tagi/kategorie tematyczne w języku polskim, np. Faktura, Umowa, Raport, Finanse, Notatka, Instrukcja, Programowanie, Praca, Osobiste. Odpowiedz WYŁĄCZNIE listą słów oddzielonych przecinkami, bez żadnego wstępu, dodatkowego tekstu ani znaków formatowania.\n\nDokument:\n{}\n\nTagi:",
        preview
    );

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
                if let Some(resp_text) = resp_json.get("response").and_then(|v| v.as_str()) {
                    let parsed: Vec<String> = resp_text.split(',')
                        .map(|t| t.trim().replace(|c: char| !c.is_alphanumeric(), ""))
                        .filter(|t| !t.is_empty())
                        .collect();
                    if !parsed.is_empty() {
                        return Some(parsed.join(","));
                    }
                }
            }
        }
    }
    None
}

async fn get_smart_filename_for_text(text: &str, extension: &str, model: &str) -> Option<String> {
    let client = reqwest::Client::new();
    let preview = if text.len() > 2000 {
        &text[..2000]
    } else {
        text
    };

    let prompt = format!(
        "Jesteś modułem organizacji plików CADA. Przeanalizuj poniższy dokument i zaproponuj dla niego krótką, czytelną i semantyczną nazwę pliku (np. Faktura_Za_Internet_Maj_2023, Przepis_Na_Ciasto, Umowa_O_Prace_Jan_Kowalski). Używaj znaków podkreślenia zamiast spacji. Odpowiedz WYŁĄCZNIE samą nazwą pliku (bez rozszerzenia, bez wstępu, bez formatowania).\n\nDokument:\n{}\n\nNazwa pliku:",
        preview
    );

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
                if let Some(resp_text) = resp_json.get("response").and_then(|v| v.as_str()) {
                    let mut name = resp_text.trim().replace(" ", "_").replace(|c: char| !c.is_alphanumeric() && c != '_', "");
                    if !name.is_empty() {
                        if !extension.is_empty() {
                            name.push_str(".");
                            name.push_str(extension);
                        }
                        return Some(name);
                    }
                }
            }
        }
    }
    None
}

async fn select_ollama_model(client: &reqwest::Client, preferred_model: &str) -> String {
    if let Ok(resp) = client.get("http://localhost:11434/api/tags").send().await {
        if resp.status().is_success() {
            if let Ok(resp_json) = resp.json::<serde_json::Value>().await {
                if let Some(models) = resp_json.get("models").and_then(|m| m.as_array()) {
                    for m in models {
                        if let Some(name) = m.get("name").and_then(|n| n.as_str()) {
                            if name == preferred_model {
                                return name.to_string();
                            }
                        }
                    }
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

fn chunk_text(text: &str, chunk_size: usize, overlap: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut chunks = Vec::new();
    let mut start = 0;
    
    while start < chars.len() {
        let end = std::cmp::min(start + chunk_size, chars.len());
        let chunk: String = chars[start..end].iter().collect();
        chunks.push(chunk);
        
        if end == chars.len() {
            break;
        }
        start += chunk_size - overlap;
    }
    chunks
}

async fn generate_qa_cache_for_file(
    db: Arc<crate::db::Database>,
    embedder: Arc<OllamaEmbedder>,
    text_content: &str,
    rel_path: &str,
    model: &str,
) {
    info!("Generating QA cache for file: {}", rel_path);
    let client = reqwest::Client::new();
    
    // Limit text content to 4000 characters to prevent prompt bloat
    let preview = if text_content.len() > 4000 {
        &text_content[..4000]
    } else {
        text_content
    };

    let prompt = format!(
        "Jesteś modułem generowania bazy pytań CADA QA. Przeanalizuj poniższy dokument i wygeneruj maksymalnie 5 prostych, konkretnych pytań i odpowiedzi (QA) w języku polskim, które użytkownik może zadać odnośnie tego dokumentu.\n\
        Każdą parę sformatuj w nowej linii DOKŁADNIE według wzoru:\n\
        Q: [pytanie] | A: [odpowiedź]\n\n\
        Odpowiedz WYŁĄCZNIE tymi paratami, bez żadnego wstępu, dodatkowego tekstu ani komentarzy.\n\n\
        Dokument:\n{}\n\n\
        Paray pytań i odpowiedzi:",
        preview
    );

    let req_body = serde_json::json!({
        "model": model,
        "prompt": prompt,
        "stream": false
    });

    let response_text = match client.post("http://localhost:11434/api/generate")
        .json(&req_body)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(resp_json) = resp.json::<serde_json::Value>().await {
                resp_json.get("response").and_then(|v| v.as_str()).map(|s| s.to_string())
            } else {
                None
            }
        }
        _ => None,
    };

    let response_text = match response_text {
        Some(t) => t,
        None => {
            warn!("Failed to generate QA response from local LLM for {}", rel_path);
            return;
        }
    };

    let parent_record = match db.get(rel_path) {
        Ok(Some(rec)) => rec,
        _ => {
            warn!("Parent file record not found in DB for QA cache: {}", rel_path);
            return;
        }
    };

    let mut qa_idx = 0;
    for line in response_text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        // Parse Q: ... | A: ...
        if line.starts_with("Q:") {
            if let Some(pipe_pos) = line.find('|') {
                let question_part = &line[..pipe_pos];
                let answer_part = &line[pipe_pos + 1..];

                let question = question_part.trim_start_matches("Q:").trim().to_string();
                let answer = answer_part.trim_start_matches("A:").trim().to_string();

                if question.is_empty() || answer.is_empty() {
                    continue;
                }

                info!("Generated QA Pair for '{}':\nQ: {}\nA: {}", rel_path, question, answer);

                // Generate vector embedding for the question
                match embedder.generate_embedding(&question).await {
                    Ok(question_vec) => {
                        let qa_path = format!("{}#qa_{}", rel_path, qa_idx);
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();

                        let qa_record = crate::db::FileRecord {
                            id: 0,
                            path: qa_path.clone(),
                            size: (question.len() + answer.len()) as u64,
                            modified_at: now,
                            is_dir: false,
                            content_text: Some(format!("Q: {} | A: {}", question, answer)),
                            tags: None,
                            virtual_name: None,
                        };

                        match db.insert_or_update(&qa_record) {
                            Ok(qa_file_id) => {
                                if let Err(e) = db.add_vector(qa_file_id as u64, &question_vec) {
                                    error!("Failed to save QA vector to Turbovec index for {}: {}", qa_path, e);
                                } else {
                                    if let Err(e) = db.insert_qa_cache(parent_record.id, qa_file_id, &question, &answer) {
                                        error!("Failed to insert QA cache into SQLite: {}", e);
                                    } else {
                                        info!("Saved QA cache entry for {} (id={})", qa_path, qa_file_id);
                                        qa_idx += 1;
                                    }
                                }
                            }
                            Err(e) => {
                                error!("Failed to insert QA file record for {}: {}", qa_path, e);
                            }
                        }
                    }
                    Err(e) => {
                        error!("Failed to generate embedding for QA question '{}': {}", question, e);
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub async fn run_image_ocr(physical_path: &std::path::Path) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let path = physical_path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let res: Result<String, Box<dyn std::error::Error + Send + Sync>> = rt.block_on(async {
            use windows::core::HSTRING;
            use windows::Storage::StorageFile;
            use windows::Storage::FileAccessMode;
            use windows::Graphics::Imaging::BitmapDecoder;
            use windows::Media::Ocr::OcrEngine;

            let path_str = path.to_string_lossy().to_string();
            let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(&path_str))?.await?;
            let stream = file.OpenAsync(FileAccessMode::Read)?.await?;
            let decoder = BitmapDecoder::CreateAsync(&stream)?.await?;
            let software_bitmap = decoder.GetSoftwareBitmapAsync()?.await?;

            let ocr_engine = OcrEngine::TryCreateFromUserProfileLanguages()?;
            let ocr_result = ocr_engine.RecognizeAsync(&software_bitmap)?.await?;
            let text = ocr_result.Text()?.to_string();
            Ok(text)
        });
        res
    }).await?
}

#[cfg(target_os = "windows")]
pub async fn run_pdf_ocr(physical_path: &std::path::Path) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let path = physical_path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let res: Result<String, Box<dyn std::error::Error + Send + Sync>> = rt.block_on(async {
            use windows::core::HSTRING;
            use windows::Storage::StorageFile;
            use windows::Data::Pdf::PdfDocument;
            use windows::Storage::Streams::InMemoryRandomAccessStream;
            use windows::Graphics::Imaging::BitmapDecoder;
            use windows::Media::Ocr::OcrEngine;

            let path_str = path.to_string_lossy().to_string();
            let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(&path_str))?.await?;
            let pdf_doc = PdfDocument::LoadFromFileAsync(&file)?.await?;
            let page_count = pdf_doc.PageCount()?;

            let ocr_engine = OcrEngine::TryCreateFromUserProfileLanguages()?;
            let mut extracted_text = String::new();

            for i in 0..page_count {
                if let Ok(page) = pdf_doc.GetPage(i) {
                    if let Ok(stream) = InMemoryRandomAccessStream::new() {
                        if let Ok(action) = page.RenderToStreamAsync(&stream) {
                            if action.await.is_ok() {
                                if let Ok(op) = BitmapDecoder::CreateAsync(&stream) {
                                    if let Ok(decoder) = op.await {
                                        if let Ok(op2) = decoder.GetSoftwareBitmapAsync() {
                                            if let Ok(software_bitmap) = op2.await {
                                                if let Ok(op3) = ocr_engine.RecognizeAsync(&software_bitmap) {
                                                    if let Ok(ocr_result) = op3.await {
                                                        if let Ok(page_text) = ocr_result.Text() {
                                                            extracted_text.push_str(&page_text.to_string());
                                                            extracted_text.push('\n');
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            Ok(extracted_text)
        });
        res
    }).await?
}

#[cfg(not(target_os = "windows"))]
pub async fn run_image_ocr(_physical_path: &std::path::Path) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    Ok(String::new())
}

#[cfg(not(target_os = "windows"))]
pub async fn run_pdf_ocr(_physical_path: &std::path::Path) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[tokio::test]
    #[cfg(target_os = "windows")]
    async fn test_run_image_ocr_non_existent_file() {
        let path = Path::new("non_existent_file_xyz_123.png");
        let result = run_image_ocr(path).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    #[cfg(target_os = "windows")]
    async fn test_run_pdf_ocr_non_existent_file() {
        let path = Path::new("non_existent_file_xyz_123.pdf");
        let result = run_pdf_ocr(path).await;
        assert!(result.is_err());
    }
}
