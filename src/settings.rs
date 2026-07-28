use std::sync::RwLock;
use std::path::{Path, PathBuf};
use std::fs;
use serde::{Serialize, Deserialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: std::collections::HashMap<String, String>,
    pub enabled: bool,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            command: String::new(),
            args: Vec::new(),
            env: std::collections::HashMap::new(),
            enabled: true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct AppSettings {
    pub target_model: String,
    pub recommendation_threshold: f32,
    pub search_threshold: f32,
    pub recommendations_enabled: bool,
    pub onboarding_completed: bool,
    pub mmr_enabled: bool,
    pub mmr_lambda: f32,
    pub qa_cache_enabled: bool,
    pub qa_cache_threshold: f32,
    pub spd_rag_enabled: bool,
    pub hybrid_search_enabled: bool,
    pub smart_rename_enabled: bool,
    pub mcp_servers: Vec<McpServerConfig>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            target_model: "gemma4:e2b-it-qat".to_string(),
            recommendation_threshold: 0.45,
            search_threshold: 0.25,
            recommendations_enabled: true,
            onboarding_completed: false,
            mmr_enabled: true,
            mmr_lambda: 0.5,
            qa_cache_enabled: true,
            qa_cache_threshold: 0.85,
            spd_rag_enabled: false,
            hybrid_search_enabled: true,
            smart_rename_enabled: true,
            mcp_servers: Vec::new(),
        }
    }
}

impl AppSettings {
    pub fn load(storage_dir: &Path) -> Self {
        let path = storage_dir.join("settings.json");
        if path.exists() {
            if let Ok(data) = fs::read(&path) {
                if let Ok(settings) = serde_json::from_slice::<Self>(&data) {
                    return settings;
                }
            }
        }
        let default_settings = Self::default();
        let _ = Self::save_to_path(&path, &default_settings);
        default_settings
    }

    pub fn save(&self, storage_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let path = storage_dir.join("settings.json");
        Self::save_to_path(&path, self)
    }

    fn save_to_path(path: &Path, settings: &Self) -> Result<(), Box<dyn std::error::Error>> {
        let data = serde_json::to_vec_pretty(settings)?;
        fs::write(path, data)?;
        Ok(())
    }
}

pub struct SettingsManager {
    storage_dir: PathBuf,
    settings: RwLock<AppSettings>,
}

impl SettingsManager {
    pub fn new(storage_dir: PathBuf) -> Self {
        let settings = AppSettings::load(&storage_dir);
        Self {
            storage_dir,
            settings: RwLock::new(settings),
        }
    }

    pub fn get(&self) -> AppSettings {
        self.settings.read().unwrap().clone()
    }

    pub fn update(&self, new_settings: AppSettings) -> Result<(), Box<dyn std::error::Error>> {
        new_settings.save(&self.storage_dir)?;
        *self.settings.write().unwrap() = new_settings;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_settings_default_spd_rag() {
        let settings = AppSettings::default();
        assert_eq!(settings.spd_rag_enabled, false);
        assert_eq!(settings.hybrid_search_enabled, true);
    }

    #[test]
    fn test_app_settings_serialization() {
        let mut settings = AppSettings::default();
        settings.spd_rag_enabled = true;
        settings.hybrid_search_enabled = false;
        let serialized = serde_json::to_string(&settings).unwrap();
        assert!(serialized.contains("\"spd_rag_enabled\":true"));
        assert!(serialized.contains("\"hybrid_search_enabled\":false"));

        let deserialized: AppSettings = serde_json::from_str(&serialized).unwrap();
        assert_eq!(deserialized.spd_rag_enabled, true);
        assert_eq!(deserialized.hybrid_search_enabled, false);
    }

    #[test]
    fn test_app_settings_backwards_compatibility() {
        // Missing keys in JSON should fall back to default
        let json_str = r#"{"target_model":"gemma4:e2b-it-qat"}"#;
        let deserialized: AppSettings = serde_json::from_str(json_str).unwrap();
        assert_eq!(deserialized.spd_rag_enabled, false);
        assert_eq!(deserialized.hybrid_search_enabled, true);
    }

}
