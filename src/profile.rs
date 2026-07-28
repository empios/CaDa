use std::collections::HashMap;
use std::path::Path;
use std::fs;
use rand::RngCore;
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Nonce
};
use crate::db::Database;
use tracing::info;

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
pub struct BehavioralProfile {
    pub procedural_memory: ProceduralMemory,
    pub semantic_memory: SemanticMemory,
    pub episodic_memory: EpisodicMemory,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
pub struct ProceduralMemory {
    pub file_frequencies: HashMap<String, u32>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
pub struct SemanticMemory {
    pub keywords: Vec<(String, u32)>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
pub struct EpisodicMemory {
    pub timeline: Vec<TimelineEvent>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
pub struct TimelineEvent {
    pub timestamp: u64,
    pub file_path: String,
    pub event_type: String,
    pub details_summary: Option<String>,
}

const STOP_WORDS: &[&str] = &[
    "the", "and", "a", "of", "to", "in", "is", "that", "it", "on", "for", "with", "as", "was", "at", "by", "an", "be", "this", "are", "from",
    "oraz", "jest", "jego", "dla", "jako", "nie", "lecz", "taki", "tego", "tylko", "więc", "sobie", "przez", "przy", "jestem", "mamy", "będzie",
    "with", "have", "they", "then", "were", "what", "when", "where", "who", "whom", "this", "that", "from", "your", "with"
];

impl BehavioralProfile {
    pub fn generate(db: &Database) -> Result<Self, Box<dyn std::error::Error>> {
        let interactions = db.get_interactions()?;

        // 1. Procedural Memory: Frequency of file interactions
        let mut file_frequencies = HashMap::new();
        for interaction in &interactions {
            *file_frequencies.entry(interaction.file_path.clone()).or_insert(0) += 1;
        }

        // 2. Semantic Memory: Keyword frequency extraction from deltas
        let mut word_counts = HashMap::new();
        for interaction in &interactions {
            if let Some(details) = &interaction.details {
                // Focus on lines added in diffs
                for line in details.lines() {
                    if line.starts_with("+ ") {
                        let content = &line[2..];
                        for word in content.split_whitespace() {
                            // Clean up word (strip non-alphanumeric chars)
                            let cleaned: String = word
                                .chars()
                                .filter(|c| c.is_alphanumeric())
                                .collect::<String>()
                                .to_lowercase();
                                
                            if cleaned.len() >= 4 && !STOP_WORDS.contains(&cleaned.as_str()) {
                                *word_counts.entry(cleaned).or_insert(0) += 1;
                            }
                        }
                    }
                }
            }
        }
        
        let mut keywords: Vec<(String, u32)> = word_counts.into_iter().collect();
        keywords.sort_by(|a, b| b.1.cmp(&a.1));
        keywords.truncate(20);

        // 3. Episodic Memory: activity timeline (limit to latest 100 events)
        let mut timeline = Vec::new();
        for interaction in interactions.iter().take(100) {
            let details_summary = interaction.details.as_ref().map(|d| {
                // Extract a small summary snippet of the diff
                let lines: Vec<&str> = d.lines().collect();
                if lines.len() > 3 {
                    format!("{} (+ {} more lines)", lines[..3].join("\n"), lines.len() - 3)
                } else {
                    d.clone()
                }
            });

            timeline.push(TimelineEvent {
                timestamp: interaction.timestamp,
                file_path: interaction.file_path.clone(),
                event_type: interaction.event_type.clone(),
                details_summary,
            });
        }

        Ok(Self {
            procedural_memory: ProceduralMemory { file_frequencies },
            semantic_memory: SemanticMemory { keywords },
            episodic_memory: EpisodicMemory { timeline },
        })
    }
}

pub fn get_or_create_key(storage_dir: &Path) -> Result<[u8; 32], Box<dyn std::error::Error>> {
    let key_path = storage_dir.join("secret.key");
    if key_path.exists() {
        let key_bytes = fs::read(&key_path)?;
        if key_bytes.len() == 32 {
            let mut key = [0u8; 32];
            key.copy_from_slice(&key_bytes);
            return Ok(key);
        }
    }
    
    // Generate new key
    let mut key = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key);
    fs::write(&key_path, &key)?;
    info!("Generated new behavioral profile secret key at {:?}", key_path);
    Ok(key)
}

pub fn save_encrypted_profile(
    storage_dir: &Path,
    profile: &BehavioralProfile,
) -> Result<(), Box<dyn std::error::Error>> {
    let key = get_or_create_key(storage_dir)?;
    let json_bytes = serde_json::to_vec(profile)?;
    
    // Encrypt using ChaCha20Poly1305
    let cipher = ChaCha20Poly1305::new_from_slice(&key)
        .map_err(|e| Box::<dyn std::error::Error>::from(format!("ChaCha20Poly1305 key init error: {:?}", e)))?;
    let mut nonce_bytes = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    
    let ciphertext = cipher.encrypt(nonce, json_bytes.as_slice())
        .map_err(|e| format!("ChaCha20Poly1305 encryption failed: {:?}", e))?;
        
    // Save nonce + ciphertext
    let mut output = nonce_bytes.to_vec();
    output.extend(ciphertext);
    
    let profile_path = storage_dir.join("profile.enc");
    fs::write(&profile_path, output)?;
    info!("Saved encrypted behavioral profile to {:?}", profile_path);
    Ok(())
}

pub fn load_encrypted_profile(
    storage_dir: &Path,
) -> Result<BehavioralProfile, Box<dyn std::error::Error>> {
    let profile_path = storage_dir.join("profile.enc");
    if !profile_path.exists() {
        return Err("Encrypted profile file does not exist".into());
    }
    
    let key = get_or_create_key(storage_dir)?;
    let encrypted_data = fs::read(&profile_path)?;
    
    if encrypted_data.len() < 12 {
        return Err("Invalid encrypted profile file (too small)".into());
    }
    
    let (nonce_bytes, ciphertext) = encrypted_data.split_at(12);
    let nonce = Nonce::from_slice(nonce_bytes);
    
    let cipher = ChaCha20Poly1305::new_from_slice(&key)
        .map_err(|e| Box::<dyn std::error::Error>::from(format!("ChaCha20Poly1305 key init error: {:?}", e)))?;
    let decrypted_bytes = cipher.decrypt(nonce, ciphertext)
        .map_err(|e| format!("ChaCha20Poly1305 decryption failed: {:?}", e))?;
        
    let profile: BehavioralProfile = serde_json::from_slice(&decrypted_bytes)?;
    Ok(profile)
}
