use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, oneshot};
use tokio::process::{Child, ChildStdin};
use tokio::io::{BufReader, AsyncBufReadExt, AsyncWriteExt};
use serde_json::Value;
use crate::settings::{McpServerConfig, SettingsManager};

pub struct McpClient {
    #[allow(dead_code)]
    pub name: String,
    stdin: Arc<Mutex<ChildStdin>>,
    pending_requests: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>,
    next_id: Arc<Mutex<u64>>,
    child: Arc<Mutex<Child>>,
}

impl McpClient {
    pub async fn spawn(config: &McpServerConfig) -> Result<Self, String> {
        let mut cmd = tokio::process::Command::new(&config.command);
        cmd.args(&config.args);
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        for (k, v) in &config.env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().map_err(|e| format!("Failed to spawn process: {}", e))?;
        let stdin = child.stdin.take().ok_or("Failed to open stdin")?;
        let stdout = child.stdout.take().ok_or("Failed to open stdout")?;
        let stderr = child.stderr.take().ok_or("Failed to open stderr")?;

        let pending_requests: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>> = Arc::new(Mutex::new(HashMap::new()));
        let next_id = Arc::new(Mutex::new(1u64));
        let stdin_locked = Arc::new(Mutex::new(stdin));

        let pending_requests_clone = pending_requests.clone();
        let name_clone = config.name.clone();

        // Read stdout in background
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                tracing::debug!("MCP [{}] <- stdout: {}", name_clone, line);
                if let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line) {
                    if let Some(id) = msg.get("id").and_then(|i| i.as_u64()) {
                        let mut pending = pending_requests_clone.lock().await;
                        if let Some(tx) = pending.remove(&id) {
                            let res = if let Some(error) = msg.get("error") {
                                let msg_str = error.get("message")
                                    .and_then(|m| m.as_str())
                                    .unwrap_or("Unknown error");
                                Err(msg_str.to_string())
                            } else {
                                Ok(msg.get("result").cloned().unwrap_or(Value::Null))
                            };
                            let _ = tx.send(res);
                        }
                    } else {
                        // Log notifications
                        if let Some(method) = msg.get("method").and_then(|m| m.as_str()) {
                            tracing::info!("MCP [{}] notification method: {}", name_clone, method);
                        }
                    }
                }
            }
            tracing::info!("MCP [{}] stdout stream ended.", name_clone);
        });

        // Read stderr in background
        let name_err_clone = config.name.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                tracing::warn!("MCP [{}] stderr: {}", name_err_clone, line);
            }
        });

        let client = Self {
            name: config.name.clone(),
            stdin: stdin_locked,
            pending_requests,
            next_id,
            child: Arc::new(Mutex::new(child)),
        };

        client.initialize().await?;

        Ok(client)
    }

    async fn initialize(&self) -> Result<(), String> {
        let params = serde_json::json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {
                "resources": {},
                "tools": {}
            },
            "clientInfo": {
                "name": "cada-host",
                "version": "0.1.0"
            }
        });

        let _ = self.send_request("initialize", params).await?;
        self.send_notification("notifications/initialized", serde_json::json!({})).await?;
        Ok(())
    }

    pub async fn send_request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = {
            let mut next = self.next_id.lock().await;
            let current = *next;
            *next += 1;
            current
        };

        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
            "id": id
        });

        let mut req_str = serde_json::to_string(&request).map_err(|e| e.to_string())?;
        req_str.push('\n');

        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending_requests.lock().await;
            pending.insert(id, tx);
        }

        {
            let mut stdin = self.stdin.lock().await;
            stdin.write_all(req_str.as_bytes()).await.map_err(|e| e.to_string())?;
            stdin.flush().await.map_err(|e| e.to_string())?;
        }

        match tokio::time::timeout(tokio::time::Duration::from_secs(10), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("Connection to MCP server was closed".to_string()),
            Err(_) => {
                let mut pending = self.pending_requests.lock().await;
                pending.remove(&id);
                Err("Request timed out".to_string())
            }
        }
    }

    pub async fn send_notification(&self, method: &str, params: Value) -> Result<(), String> {
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });

        let mut req_str = serde_json::to_string(&request).map_err(|e| e.to_string())?;
        req_str.push('\n');

        let mut stdin = self.stdin.lock().await;
        stdin.write_all(req_str.as_bytes()).await.map_err(|e| e.to_string())?;
        stdin.flush().await.map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn kill(&self) {
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
    }

    pub async fn is_alive(&self) -> bool {
        let mut child = self.child.lock().await;
        match child.try_wait() {
            Ok(None) => true,
            _ => false,
        }
    }
}

pub struct RunningClient {
    pub client: Option<Arc<McpClient>>,
    pub config: McpServerConfig,
    pub status: String,
}

pub struct McpManager {
    clients: Arc<Mutex<HashMap<String, RunningClient>>>,
    settings_manager: Arc<SettingsManager>,
}

impl McpManager {
    pub fn new(settings_manager: Arc<SettingsManager>) -> Self {
        Self {
            clients: Arc::new(Mutex::new(HashMap::new())),
            settings_manager,
        }
    }

    pub async fn sync_with_settings(&self) -> Result<(), String> {
        let settings = self.settings_manager.get();
        let mut clients = self.clients.lock().await;

        let mut active_names = std::collections::HashSet::new();

        for config in settings.mcp_servers {
            if !config.enabled {
                continue;
            }
            active_names.insert(config.name.clone());

            let should_start = if let Some(running) = clients.get(&config.name) {
                // If it failed or config changed, restart
                running.client.is_none()
                    || running.config.command != config.command
                    || running.config.args != config.args
                    || running.config.env != config.env
            } else {
                true
            };

            if should_start {
                if let Some(old_running) = clients.remove(&config.name) {
                    if let Some(client) = old_running.client {
                        client.kill().await;
                    }
                }

                tracing::info!("Starting MCP server: {}", config.name);
                match McpClient::spawn(&config).await {
                    Ok(client) => {
                        clients.insert(config.name.clone(), RunningClient {
                            client: Some(Arc::new(client)),
                            config: config.clone(),
                            status: "Connected".to_string(),
                        });
                        tracing::info!("Successfully started MCP server: {}", config.name);
                    }
                    Err(e) => {
                        tracing::error!("Failed to start MCP server {}: {}", config.name, e);
                        clients.insert(config.name.clone(), RunningClient {
                            client: None,
                            config: config.clone(),
                            status: format!("Error: {}", e),
                        });
                    }
                }
            }
        }

        // Stop clients that are no longer enabled/present
        let to_remove: Vec<String> = clients.keys()
            .filter(|name| !active_names.contains(*name))
            .cloned()
            .collect();

        for name in to_remove {
            tracing::info!("Stopping MCP server: {}", name);
            if let Some(running) = clients.remove(&name) {
                if let Some(client) = running.client {
                    client.kill().await;
                }
            }
        }

        Ok(())
    }

    pub async fn get_status_details(&self) -> Vec<serde_json::Value> {
        self.check_alive_and_update_status().await;
        
        let clients = self.clients.lock().await;
        let mut list = Vec::new();

        for (name, running) in clients.iter() {
            let mut tools = Vec::new();
            let mut resources = Vec::new();

            if let Some(ref client) = running.client {
                // Fetch tools list
                if let Ok(tools_res) = client.send_request("tools/list", serde_json::json!({})).await {
                    if let Some(arr) = tools_res.get("tools").and_then(|t| t.as_array()) {
                        tools = arr.clone();
                    }
                }
                // Fetch resources list
                if let Ok(res_res) = client.send_request("resources/list", serde_json::json!({})).await {
                    if let Some(arr) = res_res.get("resources").and_then(|r| r.as_array()) {
                        resources = arr.clone();
                    }
                }
            }

            list.push(serde_json::json!({
                "name": name,
                "enabled": running.config.enabled,
                "status": running.status,
                "command": running.config.command,
                "args": running.config.args,
                "env": running.config.env,
                "tools": tools,
                "resources": resources
            }));
        }

        list
    }

    pub async fn call_tool(&self, server_name: &str, tool_name: &str, arguments: Value) -> Result<Value, String> {
        let clients = self.clients.lock().await;
        let running = clients.get(server_name).ok_or_else(|| format!("Server '{}' not found", server_name))?;
        let client = running.client.as_ref().ok_or_else(|| format!("Server '{}' is not running", server_name))?;

        client.send_request("tools/call", serde_json::json!({
            "name": tool_name,
            "arguments": arguments
        })).await
    }

    pub async fn fetch_matching_resources(&self, query: &str) -> Vec<(String, String, String)> {
        self.check_alive_and_update_status().await;

        let query_words: Vec<String> = query
            .to_lowercase()
            .split_whitespace()
            .map(|w| w.chars().filter(|c| c.is_alphanumeric()).collect())
            .filter(|w: &String| w.len() > 2)
            .collect();

        if query_words.is_empty() {
            return Vec::new();
        }

        let clients = self.clients.lock().await;
        let mut matched = Vec::new();

        for (name, running) in clients.iter() {
            let client = match &running.client {
                Some(c) => c,
                None => continue,
            };

            let list_res = match client.send_request("resources/list", serde_json::json!({})).await {
                Ok(res) => res,
                Err(_) => continue,
            };

            if let Some(resources) = list_res.get("resources").and_then(|r| r.as_array()) {
                for r in resources {
                    let r_name = r.get("name").and_then(|n| n.as_str()).unwrap_or("");
                    let r_desc = r.get("description").and_then(|d| d.as_str()).unwrap_or("");
                    let r_uri = r.get("uri").and_then(|u| u.as_str()).unwrap_or("");

                    let name_lower = r_name.to_lowercase();
                    let desc_lower = r_desc.to_lowercase();
                    let uri_lower = r_uri.to_lowercase();

                    let mut matches = false;
                    for word in &query_words {
                        if name_lower.contains(word) || desc_lower.contains(word) || uri_lower.contains(word) {
                            matches = true;
                            break;
                        }
                    }

                    if matches && !r_uri.is_empty() {
                        let read_res = match client.send_request("resources/read", serde_json::json!({
                            "uri": r_uri
                        })).await {
                            Ok(res) => res,
                            Err(_) => continue,
                        };

                        if let Some(contents) = read_res.get("contents").and_then(|c| c.as_array()) {
                            for content_item in contents {
                                if let Some(text) = content_item.get("text").and_then(|t| t.as_str()) {
                                    matched.push((name.clone(), r_uri.to_string(), text.to_string()));
                                }
                            }
                        }
                    }
                }
            }
        }

        matched
    }

    pub async fn stop_all(&self) {
        let mut clients = self.clients.lock().await;
        for (name, running) in clients.drain() {
            tracing::info!("Stopping MCP server: {}", name);
            if let Some(client) = running.client {
                client.kill().await;
            }
        }
    }

    async fn check_alive_and_update_status(&self) {
        let mut clients = self.clients.lock().await;
        for running in clients.values_mut() {
            if let Some(ref client) = running.client {
                if !client.is_alive().await {
                    running.status = "Disconnected (Process terminated)".to_string();
                    running.client = None;
                }
            }
        }
    }
}
