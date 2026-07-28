use rusqlite::{params, Connection, Result};
use std::path::Path;
use std::sync::Mutex;
use turbovec::IdMapIndex;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileRecord {
    #[allow(dead_code)]
    pub id: i64,
    pub path: String,
    pub size: u64,
    pub modified_at: u64,
    pub is_dir: bool,
    pub content_text: Option<String>,
    pub tags: Option<String>,
    pub virtual_name: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct InteractionRecord {
    pub id: i64,
    pub file_path: String,
    pub event_type: String,
    pub timestamp: u64,
    pub details: Option<String>,
    pub summary: Option<String>,
}


pub struct Database {
    conn: Mutex<Connection>,
    index_path: std::path::PathBuf,
    index: Mutex<IdMapIndex>,
}

impl Database {
    pub fn new<P: AsRef<Path>>(db_path: P, index_path: P) -> Result<Self> {
        let conn = Connection::open(&db_path)?;
        
        // Use WAL mode for better performance under concurrent read/write
        let _ = conn.execute("PRAGMA journal_mode = WAL;", []);
        let _ = conn.execute("PRAGMA busy_timeout = 5000;", []);
        let _ = conn.execute("PRAGMA foreign_keys = ON;", []);
        
        conn.execute(
            "CREATE TABLE IF NOT EXISTS files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT UNIQUE,
                size INTEGER NOT NULL,
                modified_at INTEGER NOT NULL,
                is_dir INTEGER NOT NULL,
                content_text TEXT
            )",
            [],
        )?;

        conn.execute(
            "CREATE TABLE IF NOT EXISTS interactions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_path TEXT NOT NULL,
                event_type TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                details TEXT
            )",
            [],
        )?;

        conn.execute(
            "CREATE TABLE IF NOT EXISTS file_embeddings (
                file_id INTEGER PRIMARY KEY,
                embedding BLOB NOT NULL,
                FOREIGN KEY(file_id) REFERENCES files(id) ON DELETE CASCADE
            )",
            [],
        )?;

        conn.execute(
            "CREATE TABLE IF NOT EXISTS qa_cache (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_id INTEGER NOT NULL,
                qa_file_id INTEGER NOT NULL UNIQUE,
                question TEXT NOT NULL,
                answer TEXT NOT NULL,
                FOREIGN KEY(file_id) REFERENCES files(id) ON DELETE CASCADE,
                FOREIGN KEY(qa_file_id) REFERENCES files(id) ON DELETE CASCADE
            )",
            [],
        )?;

        // Create FTS5 virtual table for files
        conn.execute(
            "CREATE VIRTUAL TABLE IF NOT EXISTS files_fts USING fts5(
                file_id UNINDEXED,
                path,
                content_text,
                tokenize=\"unicode61 remove_diacritics 1\"
            )",
            [],
        )?;

        // Migration: add 'summary' column if not present
        let _ = conn.execute("ALTER TABLE interactions ADD COLUMN summary TEXT;", []);

        // Migration: add 'tags' column to files if not present
        let _ = conn.execute("ALTER TABLE files ADD COLUMN tags TEXT;", []);

        // Migration: add 'virtual_name' column to files if not present
        let _ = conn.execute("ALTER TABLE files ADD COLUMN virtual_name TEXT;", []);

        // Check if files_fts needs backfilling from existing files
        let files_count: i64 = conn.query_row("SELECT COUNT(*) FROM files WHERE is_dir = 0", [], |r| r.get(0)).unwrap_or(0);
        let fts_count: i64 = conn.query_row("SELECT COUNT(*) FROM files_fts", [], |r| r.get(0)).unwrap_or(0);
        if files_count > 0 && fts_count == 0 {
            tracing::info!("Backfilling FTS index from existing files...");
            let _ = conn.execute(
                "INSERT INTO files_fts (file_id, path, content_text)
                 SELECT id, path, COALESCE(content_text, '') FROM files WHERE is_dir = 0",
                [],
            );
        }

        // Initialize or load Turbovec IdMapIndex
        let index = if index_path.as_ref().exists() {
            IdMapIndex::load(&index_path).unwrap_or_else(|e| {
                tracing::error!("Failed to load Turbovec index: {:?}, creating new one", e);
                IdMapIndex::new(768, 4).unwrap()
            })
        } else {
            IdMapIndex::new(768, 4).unwrap()
        };
        
        Ok(Self {
            conn: Mutex::new(conn),
            index_path: index_path.as_ref().to_path_buf(),
            index: Mutex::new(index),
        })
    }

    pub fn insert_or_update(&self, record: &FileRecord) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        let is_dir_val = if record.is_dir { 1 } else { 0 };
        
        conn.execute(
            "INSERT INTO files (path, size, modified_at, is_dir, content_text, tags, virtual_name)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(path) DO UPDATE SET
                size = excluded.size,
                modified_at = excluded.modified_at,
                is_dir = excluded.is_dir,
                content_text = excluded.content_text,
                tags = excluded.tags,
                virtual_name = excluded.virtual_name",
            params![
                record.path,
                record.size as i64,
                record.modified_at as i64,
                is_dir_val,
                record.content_text,
                record.tags,
                record.virtual_name,
            ],
        )?;

        let mut stmt = conn.prepare("SELECT id FROM files WHERE path = ?1")?;
        let id: i64 = stmt.query_row(params![record.path], |row| row.get(0))?;

        // Sync FTS index
        conn.execute("DELETE FROM files_fts WHERE file_id = ?1", params![id])?;
        if !record.is_dir {
            conn.execute(
                "INSERT INTO files_fts (file_id, path, content_text) VALUES (?1, ?2, ?3)",
                params![id, record.path, record.content_text.as_deref().unwrap_or("")],
            )?;
        }

        Ok(id)
    }

    pub fn delete(&self, path: &str) -> Result<Vec<i64>> {
        let conn = self.conn.lock().unwrap();
        
        // Find IDs of the file, any nested files, and any chunks belonging to this file
        let prefix = if path == "\\" {
            "\\".to_string()
        } else {
            format!("{}\\", path)
        };
        let query_param = format!("{}%", prefix);
        let chunk_param = format!("{}#chunk_%", path);

        let mut stmt = conn.prepare("SELECT id FROM files WHERE path = ?1 OR path LIKE ?2 OR path LIKE ?3")?;
        let mut rows = stmt.query(params![path, query_param, chunk_param])?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next()? {
            ids.push(row.get(0)?);
        }

        // Delete from database
        conn.execute("DELETE FROM files WHERE path = ?1", params![path])?;
        conn.execute(
            "DELETE FROM files WHERE path LIKE ?1",
            params![format!("{}%", prefix)],
        )?;
        conn.execute(
            "DELETE FROM files WHERE path LIKE ?1",
            params![chunk_param],
        )?;
        
        // Also remove vectors from index
        if !ids.is_empty() {
            for &id in &ids {
                conn.execute("DELETE FROM files_fts WHERE file_id = ?1", params![id])?;
            }
            if let Ok(mut index) = self.index.lock() {
                for &id in &ids {
                    index.remove(id as u64);
                }
                let _ = index.write(&self.index_path);
            }
        }

        Ok(ids)
    }

    pub fn delete_chunks(&self, parent_path: &str) -> Result<Vec<i64>> {
        let conn = self.conn.lock().unwrap();
        let chunk_param = format!("{}#chunk_%", parent_path);

        let mut stmt = conn.prepare("SELECT id FROM files WHERE path LIKE ?1")?;
        let mut rows = stmt.query(params![chunk_param])?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next()? {
            ids.push(row.get(0)?);
        }

        conn.execute("DELETE FROM files WHERE path LIKE ?1", params![chunk_param])?;

        if !ids.is_empty() {
            for &id in &ids {
                conn.execute("DELETE FROM files_fts WHERE file_id = ?1", params![id])?;
            }
            if let Ok(mut index) = self.index.lock() {
                for &id in &ids {
                    index.remove(id as u64);
                }
                let _ = index.write(&self.index_path);
            }
        }

        Ok(ids)
    }

    pub fn delete_qa(&self, parent_path: &str) -> Result<Vec<i64>> {
        let conn = self.conn.lock().unwrap();
        let qa_param = format!("{}#qa_%", parent_path);

        let mut stmt = conn.prepare("SELECT id FROM files WHERE path LIKE ?1")?;
        let mut rows = stmt.query(params![qa_param])?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next()? {
            ids.push(row.get(0)?);
        }

        conn.execute("DELETE FROM files WHERE path LIKE ?1", params![qa_param])?;

        if !ids.is_empty() {
            for &id in &ids {
                conn.execute("DELETE FROM files_fts WHERE file_id = ?1", params![id])?;
            }
            if let Ok(mut index) = self.index.lock() {
                for &id in &ids {
                    index.remove(id as u64);
                }
                let _ = index.write(&self.index_path);
            }
        }

        Ok(ids)
    }

    #[allow(dead_code)]
    pub fn rename(&self, old_path: &str, new_path: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        // First rename the file/directory itself
        conn.execute(
            "UPDATE files SET path = ?1 WHERE path = ?2",
            params![new_path, old_path],
        )?;

        // If it was a directory, rename all nested paths
        let prefix = if old_path == "\\" {
            "\\".to_string()
        } else {
            format!("{}\\", old_path)
        };
        let query_param = format!("{}%", prefix);
        
        conn.execute(
            "UPDATE files SET path = ?1 || SUBSTR(path, ?2) WHERE path LIKE ?3",
            params![
                new_path,
                (old_path.len() + 1) as i64,
                query_param
            ],
        )?;

        // Also rename any chunk paths belonging to this file (e.g. old_path#chunk_1 -> new_path#chunk_1)
        let chunk_prefix_old = format!("{}#chunk_", old_path);
        let chunk_prefix_new = format!("{}#chunk_", new_path);
        let chunk_query = format!("{}%", chunk_prefix_old);
        conn.execute(
            "UPDATE files SET path = ?1 || SUBSTR(path, ?2) WHERE path LIKE ?3",
            params![
                chunk_prefix_new,
                (chunk_prefix_old.len() + 1) as i64,
                chunk_query
            ],
        )?;
        
        Ok(())
    }

    pub fn update_virtual_name(&self, id: i64, new_name: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE files SET virtual_name = ?1 WHERE id = ?2",
            params![new_name, id],
        )?;
        Ok(())
    }

    pub fn update_tags(&self, id: i64, tags: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE files SET tags = ?1 WHERE id = ?2",
            params![tags, id],
        )?;
        Ok(())
    }

    pub fn delete_by_id(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM files WHERE id = ?1", params![id])?;
        conn.execute("DELETE FROM files_fts WHERE file_id = ?1", params![id])?;
        if let Ok(mut index) = self.index.lock() {
            index.remove(id as u64);
            let _ = index.write(&self.index_path);
        }
        Ok(())
    }

    pub fn get(&self, path: &str) -> Result<Option<FileRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, path, size, modified_at, is_dir, content_text, tags, virtual_name FROM files WHERE path = ?1"
        )?;
        
        let mut rows = stmt.query(params![path])?;
        if let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let path: String = row.get(1)?;
            let size_i64: i64 = row.get(2)?;
            let modified_at_i64: i64 = row.get(3)?;
            let is_dir_val: i32 = row.get(4)?;
            let content_text: Option<String> = row.get(5)?;
            let tags: Option<String> = row.get(6)?;
            let virtual_name: Option<String> = row.get(7)?;
            
            Ok(Some(FileRecord {
                id,
                path,
                size: size_i64 as u64,
                modified_at: modified_at_i64 as u64,
                is_dir: is_dir_val != 0,
                content_text,
                tags,
                virtual_name,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn get_by_id(&self, id: i64) -> Result<Option<FileRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, path, size, modified_at, is_dir, content_text, tags, virtual_name FROM files WHERE id = ?1"
        )?;
        
        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let path: String = row.get(1)?;
            let size_i64: i64 = row.get(2)?;
            let modified_at_i64: i64 = row.get(3)?;
            let is_dir_val: i32 = row.get(4)?;
            let content_text: Option<String> = row.get(5)?;
            let tags: Option<String> = row.get(6)?;
            let virtual_name: Option<String> = row.get(7)?;
            
            Ok(Some(FileRecord {
                id,
                path,
                size: size_i64 as u64,
                modified_at: modified_at_i64 as u64,
                is_dir: is_dir_val != 0,
                content_text,
                tags,
                virtual_name,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn get_all_files(&self) -> Result<Vec<FileRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, path, size, modified_at, is_dir, content_text, tags, virtual_name FROM files WHERE path NOT LIKE '%#chunk_%'"
        )?;
        let mut rows = stmt.query([])?;
        let mut results = Vec::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let path: String = row.get(1)?;
            let size_i64: i64 = row.get(2)?;
            let modified_at_i64: i64 = row.get(3)?;
            let is_dir_val: i32 = row.get(4)?;
            let content_text: Option<String> = row.get(5)?;
            let tags: Option<String> = row.get(6)?;
            let virtual_name: Option<String> = row.get(7)?;
            
            results.push(FileRecord {
                id,
                path,
                size: size_i64 as u64,
                modified_at: modified_at_i64 as u64,
                is_dir: is_dir_val != 0,
                content_text,
                tags,
                virtual_name,
            });
        }
        Ok(results)
    }

    pub fn list_directory(&self, parent_path: &str) -> Result<Vec<FileRecord>> {
        let conn = self.conn.lock().unwrap();
        let prefix = if parent_path == "\\" {
            "".to_string()
        } else {
            parent_path.to_string()
        };
        
        let query_param = format!("{}%", prefix);
        let mut stmt = conn.prepare(
            "SELECT id, path, size, modified_at, is_dir, content_text, tags, virtual_name FROM files WHERE path LIKE ?1"
        )?;
        
        let mut rows = stmt.query(params![query_param])?;
        let mut results = Vec::new();
        
        let parent_normalized = if parent_path == "\\" {
            "\\".to_string()
        } else {
            format!("{}\\", parent_path)
        };
        
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let path: String = row.get(1)?;
            
            let is_child = if parent_path == "\\" {
                path.starts_with('\\') && !path[1..].contains('\\') && path != "\\"
            } else {
                path.starts_with(&parent_normalized) && !path[parent_normalized.len()..].contains('\\')
            };
            
            let is_chunk = path.contains("#chunk_");
            
            if is_child && !is_chunk {
                let size_i64: i64 = row.get(2)?;
                let modified_at_i64: i64 = row.get(3)?;
                let is_dir_val: i32 = row.get(4)?;
                let content_text: Option<String> = row.get(5)?;
                let tags: Option<String> = row.get(6)?;
                let virtual_name: Option<String> = row.get(7)?;
                
                results.push(FileRecord {
                    id,
                    path,
                    size: size_i64 as u64,
                    modified_at: modified_at_i64 as u64,
                    is_dir: is_dir_val != 0,
                    content_text,
                    tags,
                    virtual_name,
                });
            }
        }
        
        Ok(results)
    }

    pub fn get_all_unique_tags(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT tags FROM files WHERE tags IS NOT NULL AND tags != '' AND path NOT LIKE '%#chunk_%'")?;
        let mut rows = stmt.query([])?;
        let mut tags_set = std::collections::HashSet::new();
        while let Some(row) = rows.next()? {
            let tags_str: String = row.get(0)?;
            for tag in tags_str.split(',') {
                let trimmed = tag.trim();
                if !trimmed.is_empty() {
                    tags_set.insert(trimmed.to_string());
                }
            }
        }
        let mut sorted: Vec<String> = tags_set.into_iter().collect();
        sorted.sort();
        Ok(sorted)
    }

    pub fn get_untagged_files(&self) -> Result<Vec<FileRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, path, size, modified_at, is_dir, content_text, tags, virtual_name FROM files 
             WHERE (tags IS NULL OR tags = '') AND path NOT LIKE '%#chunk_%'"
        )?;
        let mut rows = stmt.query([])?;
        
        let mut results = Vec::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let path: String = row.get(1)?;
            let size_i64: i64 = row.get(2)?;
            let modified_at_i64: i64 = row.get(3)?;
            let is_dir_val: i32 = row.get(4)?;
            let content_text: Option<String> = row.get(5)?;
            let tags: Option<String> = row.get(6)?;
            let virtual_name: Option<String> = row.get(7)?;
            
            results.push(FileRecord {
                id,
                path,
                size: size_i64 as u64,
                modified_at: modified_at_i64 as u64,
                is_dir: is_dir_val != 0,
                content_text,
                tags,
                virtual_name,
            });
        }
        
        Ok(results)
    }

    pub fn get_files_by_tag(&self, tag: &str) -> Result<Vec<FileRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, path, size, modified_at, is_dir, content_text, tags, virtual_name FROM files 
             WHERE tags LIKE ?1 AND path NOT LIKE '%#chunk_%'"
        )?;
        let query_param = format!("%{}%", tag);
        let mut rows = stmt.query(params![query_param])?;
        let mut results = Vec::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let path: String = row.get(1)?;
            let size_i64: i64 = row.get(2)?;
            let modified_at_i64: i64 = row.get(3)?;
            let is_dir_val: i32 = row.get(4)?;
            let content_text: Option<String> = row.get(5)?;
            let tags: Option<String> = row.get(6)?;
            let virtual_name: Option<String> = row.get(7)?;
            
            let matches = if let Some(ref tags_str) = tags {
                tags_str.split(',').any(|t| t.trim().eq_ignore_ascii_case(tag))
            } else {
                false
            };
            
            if matches {
                results.push(FileRecord {
                    id,
                    path,
                    size: size_i64 as u64,
                    modified_at: modified_at_i64 as u64,
                    is_dir: is_dir_val != 0,
                    content_text,
                    tags,
                    virtual_name,
                });
            }
        }
        Ok(results)
    }

    pub fn get_by_virtual_name_or_path(&self, vpath: &str) -> Result<Option<FileRecord>> {
        if let Ok(Some(record)) = self.get(vpath) {
            return Ok(Some(record));
        }
        
        let parts: Vec<&str> = vpath.rsplitn(2, '\\').collect();
        if parts.len() == 2 {
            let parent = if parts[1].is_empty() { "\\" } else { parts[1] };
            let filename = parts[0];
            
            let parent_prefix = if parent == "\\" { "\\".to_string() } else { format!("{}\\", parent) };
            let conn = self.conn.lock().unwrap();
            let mut stmt = conn.prepare(
                "SELECT id, path, size, modified_at, is_dir, content_text, tags, virtual_name FROM files 
                 WHERE virtual_name = ?1 AND path LIKE ?2 AND path NOT LIKE ?3 LIMIT 1"
            )?;
            
            let like_param = format!("{}%", parent_prefix);
            let not_like_param = format!("{}%\\%", parent_prefix);
            
            let mut rows = stmt.query(params![filename, like_param, not_like_param])?;
            if let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let path: String = row.get(1)?;
                let size_i64: i64 = row.get(2)?;
                let modified_at_i64: i64 = row.get(3)?;
                let is_dir_val: i32 = row.get(4)?;
                let content_text: Option<String> = row.get(5)?;
                let tags: Option<String> = row.get(6)?;
                let virtual_name: Option<String> = row.get(7)?;
                
                return Ok(Some(FileRecord {
                    id,
                    path,
                    size: size_i64 as u64,
                    modified_at: modified_at_i64 as u64,
                    is_dir: is_dir_val != 0,
                    content_text,
                    tags,
                    virtual_name,
                }));
            }
        }
        
        Ok(None)
    }

    pub fn get_file_by_tag_and_name(&self, tag: &str, filename: &str) -> Result<Option<FileRecord>> {
        let files = self.get_files_by_tag(tag)?;
        for record in files {
            let name = if let Some(ref vn) = record.virtual_name {
                vn.as_str()
            } else {
                record.path.split('\\').last().unwrap_or(&record.path)
            };
            if name.eq_ignore_ascii_case(filename) {
                return Ok(Some(record.clone()));
            }
        }
        Ok(None)
    }

    pub fn add_vector(&self, id: u64, vector: &[f32]) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut index = self.index.lock().unwrap();
        let _ = index.remove(id);
        index.add_with_ids(vector, &[id])?;
        index.write(&self.index_path)?;

        let conn = self.conn.lock().unwrap();
        let blob = vector_to_blob(vector);
        conn.execute(
            "INSERT OR REPLACE INTO file_embeddings (file_id, embedding) VALUES (?1, ?2)",
            params![id as i64, blob],
        )?;
        Ok(())
    }

    pub fn get_vector(&self, id: u64) -> Result<Option<Vec<f32>>, Box<dyn std::error::Error + Send + Sync>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT embedding FROM file_embeddings WHERE file_id = ?1")?;
        let mut rows = stmt.query(params![id as i64])?;
        if let Some(row) = rows.next()? {
            let blob: Vec<u8> = row.get(0)?;
            Ok(Some(blob_to_vector(&blob)))
        } else {
            Ok(None)
        }
    }

    pub fn search_vectors(&self, query_vector: &[f32], k: usize) -> (Vec<f32>, Vec<u64>) {
        let index = self.index.lock().unwrap();
        index.search(query_vector, k)
    }

    pub fn get_indexed_count(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM files WHERE content_text IS NOT NULL AND path NOT LIKE '%#chunk_%'",
            [],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    pub fn log_interaction(&self, path: &str, event_type: &str, details: Option<&str>, summary: Option<&str>) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
            
        conn.execute(
            "INSERT INTO interactions (file_path, event_type, timestamp, details, summary) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![path, event_type, timestamp as i64, details, summary],
        )?;
        let id = conn.last_insert_rowid();
        Ok(id)
    }

    pub fn update_interaction_summary(&self, id: i64, summary: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE interactions SET summary = ?1 WHERE id = ?2",
            params![summary, id],
        )?;
        Ok(())
    }

    pub fn get_interactions(&self) -> Result<Vec<InteractionRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, file_path, event_type, timestamp, details, summary FROM interactions ORDER BY timestamp DESC LIMIT 500"
        )?;
        let mut rows = stmt.query([])?;
        let mut results = Vec::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let file_path: String = row.get(1)?;
            let event_type: String = row.get(2)?;
            let timestamp: i64 = row.get(3)?;
            let details: Option<String> = row.get(4)?;
            let summary: Option<String> = row.get(5)?;
            results.push(InteractionRecord {
                id,
                file_path,
                event_type,
                timestamp: timestamp as u64,
                details,
                summary,
            });
        }
        Ok(results)
    }

    pub fn insert_qa_cache(&self, file_id: i64, qa_file_id: i64, question: &str, answer: &str) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO qa_cache (file_id, qa_file_id, question, answer) VALUES (?1, ?2, ?3, ?4)",
            params![file_id, qa_file_id, question, answer],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn get_qa_answer(&self, qa_file_id: i64) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT answer FROM qa_cache WHERE qa_file_id = ?1")?;
        let mut rows = stmt.query(params![qa_file_id])?;
        if let Some(row) = rows.next()? {
            let answer: String = row.get(0)?;
            Ok(Some(answer))
        } else {
            Ok(None)
        }
    }

    pub fn storage_dir(&self) -> &Path {
        self.index_path.parent().unwrap_or(&self.index_path)
    }

    pub fn search_fts(&self, query: &str, limit: usize) -> Result<Vec<(i64, f32)>> {
        let conn = self.conn.lock().unwrap();
        
        let cleaned: String = query
            .chars()
            .map(|c| if c.is_alphanumeric() || c == ' ' { c } else { ' ' })
            .collect();
        let fts_query = cleaned.split_whitespace().collect::<Vec<_>>().join(" OR ");
        
        if fts_query.trim().is_empty() {
            return Ok(Vec::new());
        }

        let mut stmt = conn.prepare(
            "SELECT file_id, bm25(files_fts) 
             FROM files_fts 
             WHERE files_fts MATCH ?1 
             ORDER BY bm25(files_fts) ASC 
             LIMIT ?2"
        )?;
        
        let mut rows = stmt.query(params![fts_query, limit as i64])?;
        let mut results = Vec::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let score: f32 = row.get(1)?;
            results.push((id, score));
        }
        Ok(results)
    }
}

fn vector_to_blob(vec: &[f32]) -> Vec<u8> {
    let mut blob = Vec::with_capacity(vec.len() * 4);
    for &val in vec {
        blob.extend_from_slice(&val.to_ne_bytes());
    }
    blob
}

fn blob_to_vector(blob: &[u8]) -> Vec<f32> {
    let mut vec = Vec::with_capacity(blob.len() / 4);
    for chunk in blob.chunks_exact(4) {
        let bytes: [u8; 4] = chunk.try_into().unwrap_or([0; 4]);
        vec.push(f32::from_ne_bytes(bytes));
    }
    vec
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fts_search_and_crud() {
        let temp_dir = std::env::temp_dir();
        let db_path = temp_dir.join("test_cada_fts.db");
        let index_path = temp_dir.join("test_cada_fts.idx");
        
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(&index_path);

        let db = Database::new(&db_path, &index_path).unwrap();
        
        let record = FileRecord {
            id: 0,
            path: "test_doc.txt".to_string(),
            size: 100,
            modified_at: 123456,
            is_dir: false,
            content_text: Some("To jest testowy dokument z unikalną frazą CADA-FTS-KEYWORD-123.".to_string()),
            tags: None,
        };
        
        let file_id = db.insert_or_update(&record).unwrap();
        
        let results = db.search_fts("CADA-FTS-KEYWORD-123", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, file_id);
        
        let results_empty = db.search_fts("non_existent_xyz", 10).unwrap();
        assert_eq!(results_empty.len(), 0);
        
        let updated_record = FileRecord {
            id: file_id,
            path: "test_doc.txt".to_string(),
            size: 120,
            modified_at: 123457,
            is_dir: false,
            content_text: Some("Zmieniona treść dokumentu.".to_string()),
            tags: None,
        };
        db.insert_or_update(&updated_record).unwrap();
        
        let results_old = db.search_fts("CADA-FTS-KEYWORD-123", 10).unwrap();
        assert_eq!(results_old.len(), 0);
        
        let results_new = db.search_fts("Zmieniona", 10).unwrap();
        assert_eq!(results_new.len(), 1);
        
        db.delete("test_doc.txt").unwrap();
        let results_del = db.search_fts("Zmieniona", 10).unwrap();
        assert_eq!(results_del.len(), 0);

        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(&index_path);
    }
}

