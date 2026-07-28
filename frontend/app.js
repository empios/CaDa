// CADA Spotlight Frontend Logic
console.log("CADA app.js: Script loaded successfully!");

const API_BASE = "http://localhost:3000";

// Global App State
let appSettings = null;
let currentTab = "search";
let onboardingStep = 0;
let isCheckingEnv = false;
let selectedToolServer = "";
let selectedToolName = "";
let isCheckingDashboard = false;
let currentPullingModel = null;
let lastRagAnswer = "";
let ragAbortController = null;

// DOM Elements
const searchInput = document.getElementById("search-input");
const contentPanel = document.getElementById("content-panel");
const onboardingPanel = document.getElementById("onboarding-panel");
const loadingSpinner = document.getElementById("loading-spinner");
const searchResultsList = document.getElementById("search-results-list");
const ragAnswerBox = document.getElementById("rag-answer-box");
const ragAnswerText = document.getElementById("rag-answer-text");
const ragSourcesList = document.getElementById("rag-sources-list");
const recommendationsList = document.getElementById("recommendations-list");
const timelineList = document.getElementById("timeline-list");
const saveSettingsBtn = document.getElementById("save-settings-btn");
const settingsStatusMsg = document.getElementById("settings-status-msg");
const refreshProfileBtn = document.getElementById("refresh-profile-btn");

// Theme management
function applyTheme(theme) {
  document.body.classList.remove("theme-obsidian", "theme-sapphire", "theme-emerald", "theme-amethyst");
  document.body.classList.add(`theme-${theme}`);
}

// Check all environment checks programmatically to bypass onboarding if healthy
async function checkAllChecksHealthy() {
  let daemonHealthy = false;
  let ollamaHealthy = false;
  let vfsHealthy = false;

  // 1. Daemon check
  try {
    const res = await fetch(`${API_BASE}/status`);
    if (res.ok) {
      daemonHealthy = true;
    }
  } catch (err) {
    console.warn("Autocheck: Daemon status check failed:", err);
  }
  if (!daemonHealthy) return false;

  // 2. Ollama & Models check
  try {
    const res = await fetch(`${API_BASE}/api/check_ollama`);
    if (res.ok) {
      const data = await res.json();
      if (data.running && data.models && Array.isArray(data.models)) {
        let hasEmbedding = false;
        let hasLlm = false;
        for (const name of data.models) {
          if (name.includes("embeddinggemma")) hasEmbedding = true;
          if (name.includes("gemma4:e2b-it-qat") || name.includes("gemma4")) hasLlm = true;
        }
        if (hasEmbedding && hasLlm) {
          ollamaHealthy = true;
        }
      }
    }
  } catch (err) {
    console.warn("Autocheck: Ollama check failed:", err);
  }
  if (!ollamaHealthy) return false;

  // 3. VFS check
  if (window.__TAURI__ && typeof window.__TAURI__.invoke === "function") {
    try {
      const mounted = await window.__TAURI__.invoke("check_vfs_mounted");
      if (mounted) {
        vfsHealthy = true;
      }
    } catch (err) {
      console.warn("Autocheck: VFS check via Tauri failed:", err);
    }
  } else {
    // If not in Tauri, assume healthy for testing/development fallback
    vfsHealthy = true;
  }

  return vfsHealthy;
}

// Init function
async function init() {
  console.log("CADA app.js: init() function started!");
  const savedTheme = localStorage.getItem("cada-theme") || "obsidian";
  applyTheme(savedTheme);
  setupEventListeners();
  await checkOnboardingState();
  startPeriodicPolls();
}

// Check if onboarding is completed
async function checkOnboardingState() {
  try {
    const res = await fetch(`${API_BASE}/api/settings`);
    if (res.ok) {
      appSettings = await res.json();
      if (appSettings.onboarding_completed) {
        showSearchApp();
      } else {
        // Run auto-check to see if all components are already healthy
        const allHealthy = await checkAllChecksHealthy();
        if (allHealthy) {
          console.log("All environment checks healthy. Bypassing onboarding wizard.");
          appSettings.onboarding_completed = true;
          // Save updated settings back to daemon
          await fetch(`${API_BASE}/api/settings`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(appSettings)
          });
          showSearchApp();
        } else {
          showOnboarding();
        }
      }
    } else {
      showOnboarding(); // fallback if daemon settings endpoint fails
    }
  } catch (err) {
    console.error("Failed to connect to CADA Daemon:", err);
    showOnboarding(); // show onboarding if daemon is not running yet
  }
}

// Show standard Search Interface
function showSearchApp() {
  onboardingPanel.classList.add("hidden");
  
  // Spotlight style: Hide results panel initially if search query is empty
  const query = searchInput.value.trim();
  if (query) {
    contentPanel.classList.remove("hidden");
  } else {
    contentPanel.classList.add("hidden");
  }
  
  document.getElementById("tabs-bar").classList.remove("hidden");
  searchInput.placeholder = "Wyszukaj semantycznie pliki lub zadaj pytanie...";
  searchInput.focus();
  loadInitialData();
}

// Show Onboarding panel
function showOnboarding() {
  contentPanel.classList.add("hidden");
  document.getElementById("tabs-bar").classList.add("hidden");
  onboardingPanel.classList.remove("hidden");
  searchInput.placeholder = "Trwa konfiguracja wdrożeniowa CADA...";
  goToOnboardingStep(0);
}

// Load Recommendations, Timeline & Settings
async function loadInitialData() {
  loadRecommendations();
  loadTimeline();
  loadSettingsTab();
}

// Periodically poll recommendations and timeline
function startPeriodicPolls() {
  setInterval(() => {
    if (appSettings && appSettings.onboarding_completed) {
      loadRecommendations();
      loadTimeline();
    }
  }, 3000);

  setInterval(() => {
    if (currentTab === "settings" && appSettings && appSettings.onboarding_completed) {
      runDashboardChecks();
    }
  }, 5000);
}

// Fetch Recommendations
async function loadRecommendations() {
  try {
    const res = await fetch(`${API_BASE}/api/recommendations`);
    if (res.ok) {
      const data = await res.json();
      renderRecommendations(data.recommendations);
    }
  } catch (err) {
    console.warn("Could not poll recommendations:", err);
  }
}

// Render Recommendations
function renderRecommendations(items) {
  if (!items || items.length === 0) {
    recommendationsList.innerHTML = `<div class="weak">Brak rekomendacji.</div>`;
    return;
  }
  recommendationsList.innerHTML = items.map(item => `
    <div class="rec-item">
      <span class="rec-title" title="${item.path}">${item.name}</span>
      <div class="rec-meta">
        <span class="rec-score">${Math.round(item.score * 100)}% zgodności</span>
        <span class="rec-action" onclick="openFile('${item.path.replace(/\\/g, '\\\\')}')">Otwórz</span>
      </div>
    </div>
  `).join("");
}

// Fetch Timeline
async function loadTimeline() {
  try {
    const res = await fetch(`${API_BASE}/interactions`);
    if (res.ok) {
      const records = await res.json();
      renderTimeline(records);
    }
  } catch (err) {
    console.warn("Could not poll timeline:", err);
  }
}

// Render Timeline
function renderTimeline(records) {
  if (!records || records.length === 0) {
    timelineList.innerHTML = `<div class="weak">Brak historii.</div>`;
    return;
  }
  
  timelineList.innerHTML = records.slice(0, 15).map(record => {
    let icon = "📝";
    switch (record.event_type) {
      case "create": icon = "➕"; break;
      case "modify": icon = "✏️"; break;
      case "delete": icon = "❌"; break;
      case "access": icon = "👁️"; break;
    }
    const name = record.file_path.split(/[\\/]/).pop();
    const timeStr = formatTimestamp(record.timestamp);
    
    return `
      <div class="timeline-item">
        <div class="timeline-header">
          <span class="timeline-file" title="${record.file_path}">${icon} ${name}</span>
          <span class="weak">${timeStr}</span>
        </div>
        ${record.summary ? `<div class="timeline-summary">${record.summary}</div>` : ""}
      </div>
    `;
  }).join("");
}

// Format timestamp
function formatTimestamp(timestamp) {
  const now = Math.floor(Date.now() / 1000);
  if (now > timestamp) {
    const diff = now - timestamp;
    if (diff < 60) return "teraz";
    if (diff < 3600) return `${Math.floor(diff / 60)}m temu`;
    if (diff < 86400) return `${Math.floor(diff / 3600)}h temu`;
    return `${Math.floor(diff / 86400)}d temu`;
  }
  return "teraz";
}

// Open File on system
async function openFile(filePath) {
  try {
    await fetch(`${API_BASE}/api/open`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ path: filePath })
    });
  } catch (err) {
    console.error("Failed to request file opening:", err);
  }
}

// Tab Switching
function setupEventListeners() {
  document.querySelectorAll(".tab-btn").forEach(btn => {
    btn.addEventListener("click", () => {
      document.querySelectorAll(".tab-btn").forEach(b => b.classList.remove("active"));
      document.querySelectorAll(".tab-content").forEach(c => c.classList.remove("active"));
      
      btn.classList.add("active");
      currentTab = btn.dataset.tab;
      document.getElementById(`tab-${currentTab}`).classList.add("active");
      
      if (currentTab === "settings") {
        loadSettingsTab();
        runDashboardChecks();
        contentPanel.classList.remove("hidden");
      } else if (currentTab === "rag") {
        contentPanel.classList.remove("hidden");
        const query = searchInput.value.trim();
        if (query) {
          executeRag(query);
        }
      } else if (currentTab === "search") {
        const query = searchInput.value.trim();
        if (!query) {
          contentPanel.classList.add("hidden");
        } else {
          contentPanel.classList.remove("hidden");
          executeSearch(query);
        }
      }
      } else if (currentTab === "explorer") {
        contentPanel.classList.remove("hidden");
        loadVirtualFolders();
      } else if (currentTab === "graph") {
        contentPanel.classList.remove("hidden");
        loadKnowledgeGraph();
      }
    });
  });

  // Debounced search-on-type
  let debounceTimeout = null;
  searchInput.addEventListener("input", () => {
    if (!appSettings || !appSettings.onboarding_completed) return;
    
    const query = searchInput.value.trim();
    
    if (!query) {
      if (currentTab !== "settings") {
        contentPanel.classList.add("hidden");
      }
      searchResultsList.innerHTML = `<div class="empty-state">Wpisz frazę i kliknij Enter, aby przeszukać pliki semantycznie.</div>`;
      
      // Reset RAG tab state
      ragAnswerBox.classList.add("hidden");
      const emptyState = document.querySelector("#tab-rag .empty-state");
      if (emptyState) emptyState.classList.remove("hidden");
      ragAnswerText.innerHTML = "";
      ragSourcesList.innerHTML = "";
      
      if (debounceTimeout) clearTimeout(debounceTimeout);
      return;
    }

    if (currentTab === "search") {
      contentPanel.classList.remove("hidden");
      if (query.startsWith("/agent ")) {
        if (debounceTimeout) clearTimeout(debounceTimeout);
        searchResultsList.innerHTML = `<div class="empty-state">Wciśnij Enter, aby Agent zaproponował operacje.</div>`;
        return;
      }
      if (debounceTimeout) clearTimeout(debounceTimeout);
      debounceTimeout = setTimeout(async () => {
        await executeSearch(query);
      }, 200);
    } else if (currentTab === "rag") {
      // Ensure content panel is visible if there is input when typing in RAG tab
      contentPanel.classList.remove("hidden");
    }
  });

  // Handle Search on Enter Keypress (mainly for RAG)
  searchInput.addEventListener("keypress", async (e) => {
    if (e.key === "Enter") {
      const query = searchInput.value.trim();
      if (!query) return;
      
      if (appSettings && appSettings.onboarding_completed) {
        if (query.startsWith("/agent ")) {
          if (currentTab !== "search") {
            document.querySelector('[data-tab="search"]').click();
          }
          await executeAgentPropose(query);
          return;
        }

        if (currentTab === "search") {
          await executeSearch(query);
        } else if (currentTab === "rag") {
          contentPanel.classList.remove("hidden");
          await executeRag(query);
        }
      }
    }
  });

  // Voice Search
  const btnMic = document.getElementById("btn-mic");
  if (btnMic) {
    let mediaRecorder = null;
    let audioChunks = [];
    
    btnMic.addEventListener("click", async () => {
      if (mediaRecorder && mediaRecorder.state === "recording") {
        mediaRecorder.stop();
        btnMic.classList.remove("recording");
        return;
      }
      
      try {
        const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
        mediaRecorder = new MediaRecorder(stream);
        audioChunks = [];
        
        mediaRecorder.addEventListener("dataavailable", event => {
          audioChunks.push(event.data);
        });
        
        mediaRecorder.addEventListener("stop", async () => {
          const audioBlob = new Blob(audioChunks, { type: 'audio/webm' });
          const reader = new FileReader();
          reader.readAsDataURL(audioBlob);
          reader.onloadend = async () => {
            const base64data = reader.result;
            searchInput.placeholder = "Przetwarzanie głosu...";
            try {
              const res = await fetch(`${API_BASE}/api/voice_search`, {
                method: "POST",
                headers: { "Content-Type": "application/json" },
                body: JSON.stringify({ audio_base64: base64data })
              });
              if (res.ok) {
                const data = await res.json();
                searchInput.value = data.text;
                if (currentTab === "rag") executeRag(data.text);
                else if (currentTab === "search") {
                  contentPanel.classList.remove("hidden");
                  executeSearch(data.text);
                }
              }
            } catch (err) {
              console.error("Voice search error:", err);
            }
            searchInput.placeholder = "Wyszukaj semantycznie pliki lub zadaj pytanie...";
          };
          stream.getTracks().forEach(track => track.stop());
        });
        
        mediaRecorder.start();
        btnMic.classList.add("recording");
        searchInput.placeholder = "Nagrywanie... Kliknij ikonę mikrofonu, aby zakończyć.";
        
      } catch (err) {
        console.error("Could not access microphone:", err);
        alert("Brak dostępu do mikrofonu.");
      }
    });
  }

  // Esc Key to hide window via Tauri
  window.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      if (window.__TAURI__ && window.__TAURI__.window && typeof window.__TAURI__.window.getCurrent === "function") {
        window.__TAURI__.window.getCurrent().hide();
      }
    }
  });

  // Pull model buttons
  const btnPullEmb = document.getElementById("btn-pull-model-emb");
  if (btnPullEmb) {
    btnPullEmb.addEventListener("click", () => pullModel("embeddinggemma"));
  }
  const btnPullLlm = document.getElementById("btn-pull-model-llm");
  if (btnPullLlm) {
    btnPullLlm.addEventListener("click", () => pullModel("gemma4"));
  }

  // RAG action buttons
  const btnCopyRag = document.getElementById("btn-copy-rag");
  if (btnCopyRag) {
    btnCopyRag.addEventListener("click", copyRagAnswer);
  }
  const btnSaveNote = document.getElementById("btn-save-note");
  if (btnSaveNote) {
    btnSaveNote.addEventListener("click", saveRagNote);
  }
  const btnStopRag = document.getElementById("btn-stop-rag");
  if (btnStopRag) {
    btnStopRag.addEventListener("click", () => {
      if (ragAbortController) {
        ragAbortController.abort();
        ragAbortController = null;
      }
    });
  }

  // Settings Save Event
  saveSettingsBtn.addEventListener("click", saveSettings);
  refreshProfileBtn.addEventListener("click", loadProfileData);

  // Theme select listener
  const themeSelect = document.getElementById("settings-theme");
  if (themeSelect) {
    themeSelect.addEventListener("change", (e) => {
      const selectedTheme = e.target.value;
      localStorage.setItem("cada-theme", selectedTheme);
      applyTheme(selectedTheme);
    });
  }

  // Onboarding Navigation
  document.querySelectorAll(".next-step-btn").forEach(btn => {
    btn.addEventListener("click", () => {
      goToOnboardingStep(parseInt(btn.dataset.next));
    });
  });
  
  document.querySelectorAll(".prev-step-btn").forEach(btn => {
    btn.addEventListener("click", () => {
      goToOnboardingStep(parseInt(btn.dataset.prev));
    });
  });

  document.querySelectorAll(".refresh-checks-btn").forEach(btn => {
    btn.addEventListener("click", runOnboardingChecks);
  });

  document.getElementById("btn-finish-onboarding").addEventListener("click", finishOnboarding);

  // MCP Event Listeners
  const mcpToggleAddBtn = document.getElementById("mcp-toggle-add-form-btn");
  const mcpAddForm = document.getElementById("mcp-add-server-form");
  const mcpCancelBtn = document.getElementById("mcp-cancel-new-server-btn");
  const mcpSaveBtn = document.getElementById("mcp-save-new-server-btn");
  const mcpCloseToolBtn = document.getElementById("mcp-close-tool-panel-btn");
  const mcpRunToolBtn = document.getElementById("mcp-run-tool-btn");

  if (mcpToggleAddBtn && mcpAddForm) {
    mcpToggleAddBtn.addEventListener("click", () => {
      mcpAddForm.classList.toggle("hidden");
    });
  }

  if (mcpCancelBtn && mcpAddForm) {
    mcpCancelBtn.addEventListener("click", () => {
      mcpAddForm.classList.add("hidden");
      document.getElementById("mcp-add-name").value = "";
      document.getElementById("mcp-add-command").value = "";
      document.getElementById("mcp-add-args").value = "";
      document.getElementById("mcp-add-env").value = "{}";
    });
  }

  if (mcpSaveBtn) {
    mcpSaveBtn.addEventListener("click", async () => {
      const name = document.getElementById("mcp-add-name").value.trim();
      const command = document.getElementById("mcp-add-command").value.trim();
      const argsStr = document.getElementById("mcp-add-args").value.trim();
      const envStr = document.getElementById("mcp-add-env").value.trim();

      if (!name || !command) {
        alert("Nazwa i komenda są wymagane.");
        return;
      }

      let env = {};
      try {
        env = JSON.parse(envStr || "{}");
      } catch (e) {
        alert("Błędny format zmiennych środowiskowych (musi być poprawny JSON).");
        return;
      }

      const args = argsStr ? argsStr.split(",").map(a => a.trim()).filter(a => a.length > 0) : [];

      if (!appSettings) appSettings = {};
      if (!appSettings.mcp_servers) appSettings.mcp_servers = [];

      if (appSettings.mcp_servers.some(s => s.name === name)) {
        alert("Serwer o takiej nazwie już istnieje.");
        return;
      }

      appSettings.mcp_servers.push({
        name,
        command,
        args,
        env,
        enabled: true
      });

      await saveSettingsSilently();
      
      mcpAddForm.classList.add("hidden");
      document.getElementById("mcp-add-name").value = "";
      document.getElementById("mcp-add-command").value = "";
      document.getElementById("mcp-add-args").value = "";
      document.getElementById("mcp-add-env").value = "{}";

      await loadMcpStatus();
    });
  }

  if (mcpCloseToolBtn) {
    mcpCloseToolBtn.addEventListener("click", () => {
      document.getElementById("mcp-call-tool-panel").classList.add("hidden");
    });
  }

  if (mcpRunToolBtn) {
    mcpRunToolBtn.addEventListener("click", async () => {
      const argsStr = document.getElementById("mcp-test-tool-args").value.trim();
      const resultBox = document.getElementById("mcp-tool-result-box");
      const resultText = document.getElementById("mcp-tool-result-text");
      const spinner = document.getElementById("mcp-tool-spinner");

      let argumentsJson = {};
      try {
        argumentsJson = JSON.parse(argsStr || "{}");
      } catch (e) {
        alert("Argumenty muszą być poprawnym JSON-em.");
        return;
      }

      spinner.classList.remove("hidden");
      resultBox.classList.add("hidden");

      try {
        const res = await fetch(`${API_BASE}/api/mcp/call_tool`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            server_name: selectedToolServer,
            tool_name: selectedToolName,
            arguments: argumentsJson
          })
        });

        if (res.ok) {
          const val = await res.json();
          resultText.textContent = JSON.stringify(val, null, 2);
        } else {
          const errText = await res.text();
          resultText.textContent = `Błąd: ${errText}`;
        }
      } catch (err) {
        resultText.textContent = `Błąd połączenia: ${err.message}`;
      } finally {
        spinner.classList.add("hidden");
        resultBox.classList.remove("hidden");
      }
    });
  }
}

// Onboarding Navigation Steps
async function goToOnboardingStep(step) {
  onboardingStep = step;
  document.querySelectorAll(".onboarding-step").forEach(s => s.classList.remove("active"));
  document.getElementById(`onboarding-step-${step}`).classList.add("active");

  // Update dots
  document.querySelectorAll(".onboarding-steps-indicator .dot").forEach((dot, idx) => {
    if (idx === step) dot.classList.add("active");
    else dot.classList.remove("active");
  });

  if (step === 1 || step === 2) {
    await runOnboardingChecks();
  }
}

// Run Health checks in Onboarding
async function runOnboardingChecks() {
  if (isCheckingEnv) return;
  isCheckingEnv = true;

  if (onboardingStep === 1) {
    updateCheckUI("ollama", "pending", "sprawdzanie...");
    updateCheckUI("embedding", "pending", "sprawdzanie...");
    updateCheckUI("llm", "pending", "sprawdzanie...");

    let ollamaRunning = false;
    let hasEmbedding = false;
    let hasLlm = false;

    try {
      const res = await fetch(`${API_BASE}/api/check_ollama`);
      if (res.ok) {
        const data = await res.json();
        if (data.running) {
          ollamaRunning = true;
          updateCheckUI("ollama", "success", "✔ Uruchomiona (Port 11434)");
          
          if (data.models && Array.isArray(data.models)) {
            for (const name of data.models) {
              if (name.includes("embeddinggemma")) hasEmbedding = true;
              if (name.includes("gemma4:e2b-it-qat") || name.includes("gemma4")) hasLlm = true;
            }
          }
        } else {
          updateCheckUI("ollama", "failure", "❌ Nieaktywna (Uruchom Ollama)");
        }
      } else {
        updateCheckUI("ollama", "failure", "❌ Błąd statusu");
      }
    } catch (err) {
      updateCheckUI("ollama", "failure", "❌ Nieaktywna (Uruchom Ollama)");
    }

    if (ollamaRunning) {
      updateCheckUI("embedding", hasEmbedding ? "success" : "failure", hasEmbedding ? "✔ Obecny" : "❌ Brak");
      updateCheckUI("llm", hasLlm ? "success" : "failure", hasLlm ? "✔ Obecny" : "❌ Brak");
    } else {
      updateCheckUI("embedding", "failure", "❌ Brak");
      updateCheckUI("llm", "failure", "❌ Brak");
    }

    const showInstructions = !ollamaRunning || !hasEmbedding || !hasLlm;
    document.getElementById("models-instructions").classList.toggle("hidden", !showInstructions);
  } 
  else if (onboardingStep === 2) {
    updateCheckUI("daemon", "pending", "sprawdzanie...");
    updateCheckUI("vfs", "pending", "sprawdzanie...");

    let daemonRunning = false;
    let vfsMounted = false;

    // 1. Check daemon API status
    try {
      const res = await fetch(`${API_BASE}/status`);
      if (res.ok) {
        daemonRunning = true;
        updateCheckUI("daemon", "success", "✔ Aktywny (Port 3000)");
      } else {
        updateCheckUI("daemon", "failure", "❌ Błąd serwera");
      }
    } catch (err) {
      updateCheckUI("daemon", "failure", "❌ Niedostępny");
    }

    // 2. Check VFS mounted using Tauri native invoke call
    if (window.__TAURI__ && typeof window.__TAURI__.invoke === "function") {
      try {
        vfsMounted = await window.__TAURI__.invoke("check_vfs_mounted");
        updateCheckUI("vfs", vfsMounted ? "success" : "failure", vfsMounted ? "✔ Zamontowany" : "❌ Niezamontowany");
      } catch (err) {
        console.error("Tauri VFS invoke failed:", err);
        updateCheckUI("vfs", "failure", "❌ Błąd weryfikacji");
      }
    } else {
      // Dev mode fallback
      updateCheckUI("vfs", "success", "✔ Zamontowany (Tauri dev)");
      vfsMounted = true;
    }

    const showInstructions = !daemonRunning || !vfsMounted;
    document.getElementById("daemon-instructions").classList.toggle("hidden", !showInstructions);
  }

  isCheckingEnv = false;
}

// Update health check UI
function updateCheckUI(id, status, text) {
  const item = document.getElementById(`check-${id}`);
  if (!item) return;

  const statusEl = item.querySelector(".check-status");
  const resultEl = item.querySelector(".check-result");

  resultEl.textContent = text;
  resultEl.className = "check-result"; // reset class

  if (status === "success") {
    statusEl.textContent = "✔";
    resultEl.classList.add("result-success");
  } else if (status === "failure") {
    statusEl.textContent = "❌";
    resultEl.classList.add("result-failure");
  } else {
    statusEl.textContent = "⏳";
    resultEl.classList.add("result-pending");
  }
}

// Finish Onboarding Wizard
async function finishOnboarding() {
  if (!appSettings) appSettings = {};
  appSettings.onboarding_completed = true;

  try {
    const res = await fetch(`${API_BASE}/api/settings`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(appSettings)
    });
    if (res.ok) {
      showSearchApp();
    } else {
      alert("Wystąpił błąd podczas zapisywania wdrożenia.");
    }
  } catch (err) {
    console.error("Save settings request failed, applying locally:", err);
    showSearchApp();
  }
}

// Execute Semantic Search
async function executeSearch(query) {
  loadingSpinner.classList.remove("hidden");
  searchResultsList.innerHTML = "";

  try {
    const res = await fetch(`${API_BASE}/search`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ query })
    });
    
    if (res.ok) {
      const results = await res.json();
      renderSearchResults(results);
    } else {
      searchResultsList.innerHTML = `<div class="empty-state">Błąd podczas wyszukiwania (Status: ${res.status}).</div>`;
    }
  } catch (err) {
    searchResultsList.innerHTML = `<div class="empty-state">Błąd połączenia z demonem CADA.</div>`;
  } finally {
    loadingSpinner.classList.add("hidden");
  }
}

// Render Search results
function renderSearchResults(results) {
  if (!results || results.length === 0) {
    searchResultsList.innerHTML = `<div class="empty-state">Brak dopasowanych plików. Wprowadź inne zapytanie.</div>`;
    return;
  }

  searchResultsList.innerHTML = results.map(res => {
    const scorePct = Math.round(res.score * 100);
    let scoreClass = "score-low";
    if (scorePct > 80) scoreClass = "score-high";
    else if (scorePct > 50) scoreClass = "score-medium";

    const name = res.path.split(/[\\/]/).pop();
    const tagsHtml = res.tags ? res.tags.split(',').map(tag => {
      const trimmed = tag.trim();
      return trimmed ? `<span class="badge-tag">${trimmed}</span>` : "";
    }).join("") : "";

    const isImage = /\.(jpg|jpeg|png|webp|bmp)$/i.test(res.path);
    const thumbnailHtml = isImage 
      ? `<img src="${API_BASE}/api/thumbnail?path=${encodeURIComponent(res.path)}" class="result-thumbnail" alt="${name}" />`
      : "";
    
    return `
      <div class="result-item">
        ${thumbnailHtml}
        <div class="result-info">
          <span class="result-title">${name}</span>
          <span class="result-path">${res.path}</span>
          <span class="result-meta">Rozmiar: ${res.size} B | Folder: ${res.is_dir ? "Tak" : "Nie"}</span>
          ${tagsHtml ? `<div class="result-tags-row">${tagsHtml}</div>` : ""}
        </div>
        <div class="result-actions">
          <span class="score-badge ${scoreClass}">${scorePct}%</span>
          <button class="open-btn" onclick="openFile('${res.path.replace(/\\/g, '\\\\')}')">Otwórz</button>
        </div>
      </div>
    `;
  }).join("");
}

// Render Markdown to HTML safely
function renderMarkdown(text) {
  if (!text) return "";
  
  // Escape HTML tags to prevent XSS
  let html = text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");

  // Code blocks (multiline)
  html = html.replace(/```([\s\S]*?)```/g, '<pre><code>$1</code></pre>');
  
  // Inline code
  html = html.replace(/`([^`\n]+)`/g, '<code>$1</code>');
  
  // Bold
  html = html.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  
  // Italics
  html = html.replace(/\*([^*]+)\*/g, '<em>$1</em>');
  
  // Headers (anchored to start of line or immediately after newline)
  html = html.replace(/^(?:###\s+)(.*$)/gim, '<h3>$1</h3>');
  html = html.replace(/^(?:##\s+)(.*$)/gim, '<h2>$1</h2>');
  html = html.replace(/^(?:#\s+)(.*$)/gim, '<h1>$1</h1>');
  
  // Bullet lists (anchored to start of line)
  html = html.replace(/^(?:\s*-\s+)(.*$)/gim, '<li>$1</li>');
  
  // Wrap list items in <ul>
  html = html.replace(/((?:<li>.*<\/li>\s*)+)/g, '<ul>$1</ul>');
  
  // Replace newlines with <br>, except inside pre/code blocks
  const parts = html.split(/(<pre>[\s\S]*?<\/pre>)/g);
  for (let i = 0; i < parts.length; i++) {
    if (!parts[i].startsWith('<pre>')) {
      parts[i] = parts[i].replace(/\n/g, '<br>');
    }
  }
  html = parts.join('');
  
  return html;
}

// Execute RAG AI query
async function executeRag(query) {
  loadingSpinner.classList.remove("hidden");
  ragAnswerBox.classList.add("hidden");
  
  const emptyState = document.querySelector("#tab-rag .empty-state");
  if (emptyState) emptyState.classList.add("hidden");

  // Show loading & stop box
  const loadingBox = document.getElementById("rag-loading-box");
  if (loadingBox) loadingBox.classList.remove("hidden");
  
  // Hide actions panel
  const ragActions = document.querySelector(".rag-actions");
  if (ragActions) ragActions.classList.add("hidden");

  ragAnswerText.innerHTML = "";
  ragSourcesList.innerHTML = "";
  lastRagAnswer = "";
  
  let tokenCount = 0;
  let startTime = null;
  const metricsText = document.getElementById("rag-metrics-text");
  if (metricsText) metricsText.textContent = "";

  if (ragAbortController) {
    ragAbortController.abort();
  }
  ragAbortController = new AbortController();
  const signal = ragAbortController.signal;

  try {
    const res = await fetch(`${API_BASE}/api/spotlight/query`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ query }),
      signal
    });
    
    if (!res.ok) {
      alert("Błąd wyszukiwania RAG");
      loadingSpinner.classList.add("hidden");
      if (loadingBox) loadingBox.classList.add("hidden");
      return;
    }

    ragAnswerBox.classList.remove("hidden");
    
    const reader = res.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";

    while (true) {
      const { value, done } = await reader.read();
      if (done) {
        break;
      }
      
      buffer += decoder.decode(value, { stream: true });
      const lines = buffer.split("\n");
      buffer = lines.pop(); // keep last incomplete line

      for (const line of lines) {
        if (line.trim() === "") continue;
        try {
          const data = JSON.parse(line);
          if (data.type === "sources") {
            if (data.sources && data.sources.length > 0) {
              ragSourcesList.innerHTML = data.sources.map(src => {
                const name = src.split(/[\\/]/).pop();
                return `
                  <div class="rag-source-item">
                    <span>${name}</span>
                    <span class="rec-action" onclick="openFile('${src.replace(/\\/g, '\\\\')}')">Otwórz</span>
                  </div>
                `;
              }).join("");
            } else {
              ragSourcesList.innerHTML = `<span class="weak">Brak źródeł</span>`;
            }
          } else if (data.type === "token") {
            if (startTime === null) {
              startTime = performance.now();
            }
            tokenCount++;
            
            lastRagAnswer += data.text;
            ragAnswerText.innerHTML = renderMarkdown(lastRagAnswer);
            
            // Calculate real-time metrics
            if (metricsText && startTime !== null) {
              const elapsed = (performance.now() - startTime) / 1000;
              const speed = elapsed > 0 ? (tokenCount / elapsed).toFixed(1) : 0;
              metricsText.textContent = `${tokenCount} tokenów w ${elapsed.toFixed(1)}s (${speed} t/s)`;
            }
          }
        } catch (e) {
          console.error("Failed to parse stream line:", line, e);
        }
      }
    }

    if (buffer.trim() !== "") {
      try {
        const data = JSON.parse(buffer);
        if (data.type === "token") {
          if (startTime === null) {
            startTime = performance.now();
          }
          tokenCount++;
          lastRagAnswer += data.text;
          ragAnswerText.innerHTML = renderMarkdown(lastRagAnswer);
          
          if (metricsText && startTime !== null) {
            const elapsed = (performance.now() - startTime) / 1000;
            const speed = elapsed > 0 ? (tokenCount / elapsed).toFixed(1) : 0;
            metricsText.textContent = `${tokenCount} tokenów w ${elapsed.toFixed(1)}s (${speed} t/s)`;
          }
        }
      } catch (e) {
        // incomplete line
      }
    }
  } catch (err) {
    if (err.name === "AbortError") {
      console.log("RAG stream aborted by user");
      ragAnswerText.innerHTML += "<br><br><span class=\"weak\">[Generowanie zatrzymane przez użytkownika]</span>";
    } else {
      console.error("RAG stream connection error:", err);
      alert("Błąd połączenia z demonem CADA");
    }
  } finally {
    loadingSpinner.classList.add("hidden");
    if (loadingBox) loadingBox.classList.add("hidden");
    if (ragActions) ragActions.classList.remove("hidden");
    ragAbortController = null;
  }
}

// Load settings into tab fields
async function loadSettingsTab() {
  try {
    const res = await fetch(`${API_BASE}/api/settings`);
    if (res.ok) {
      appSettings = await res.json();
      await populateModelDropdown(appSettings.target_model);
      document.getElementById("settings-rec-threshold").value = appSettings.recommendation_threshold;
      document.getElementById("val-rec").textContent = appSettings.recommendation_threshold;
      document.getElementById("settings-search-threshold").value = appSettings.search_threshold;
      document.getElementById("val-search").textContent = appSettings.search_threshold;
      document.getElementById("settings-rec-enabled").checked = appSettings.recommendations_enabled;
      
      // Load MMR settings
      const mmrEnabled = appSettings.mmr_enabled !== false; // default to true if undefined
      document.getElementById("settings-mmr-enabled").checked = mmrEnabled;
      document.getElementById("settings-mmr-lambda").value = appSettings.mmr_lambda !== undefined ? appSettings.mmr_lambda : 0.5;
      document.getElementById("val-mmr-lambda").textContent = (appSettings.mmr_lambda !== undefined ? appSettings.mmr_lambda : 0.5).toFixed(2);
      
      const mmrLambdaGroup = document.getElementById("group-mmr-lambda");
      if (mmrLambdaGroup) {
        mmrLambdaGroup.classList.toggle("hidden", !mmrEnabled);
      }

      // Load QA Cache settings
      const qaEnabled = appSettings.qa_cache_enabled !== false; // default to true
      document.getElementById("settings-qa-enabled").checked = qaEnabled;
      document.getElementById("settings-qa-threshold").value = appSettings.qa_cache_threshold !== undefined ? appSettings.qa_cache_threshold : 0.85;
      document.getElementById("val-qa-threshold").textContent = (appSettings.qa_cache_threshold !== undefined ? appSettings.qa_cache_threshold : 0.85).toFixed(2);
      
      const qaThresholdGroup = document.getElementById("group-qa-threshold");
      if (qaThresholdGroup) {
        qaThresholdGroup.classList.toggle("hidden", !qaEnabled);
      }

      // Load SPD-RAG settings
      const spdEnabled = appSettings.spd_rag_enabled === true; // default to false
      document.getElementById("settings-spd-enabled").checked = spdEnabled;

      // Load Hybrid Search settings
      const hybridEnabled = appSettings.hybrid_search_enabled !== false; // default to true
      document.getElementById("settings-hybrid-enabled").checked = hybridEnabled;
    }
  } catch (err) {
    console.error("Failed to load settings:", err);
  }

  // Set theme dropdown value
  const savedTheme = localStorage.getItem("cada-theme") || "obsidian";
  const themeSelect = document.getElementById("settings-theme");
  if (themeSelect) {
    themeSelect.value = savedTheme;
  }

  // Update slider label numbers on change
  document.getElementById("settings-rec-threshold").oninput = function() {
    document.getElementById("val-rec").textContent = this.value;
  };
  document.getElementById("settings-search-threshold").oninput = function() {
    document.getElementById("val-search").textContent = this.value;
  };
  
  const mmrLambdaInput = document.getElementById("settings-mmr-lambda");
  if (mmrLambdaInput) {
    mmrLambdaInput.oninput = function() {
      document.getElementById("val-mmr-lambda").textContent = parseFloat(this.value).toFixed(2);
    };
  }

  const mmrEnabledCheckbox = document.getElementById("settings-mmr-enabled");
  if (mmrEnabledCheckbox) {
    mmrEnabledCheckbox.onchange = function() {
      const mmrLambdaGroup = document.getElementById("group-mmr-lambda");
      if (mmrLambdaGroup) {
        mmrLambdaGroup.classList.toggle("hidden", !this.checked);
      }
    };
  }

  const qaThresholdInput = document.getElementById("settings-qa-threshold");
  if (qaThresholdInput) {
    qaThresholdInput.oninput = function() {
      document.getElementById("val-qa-threshold").textContent = parseFloat(this.value).toFixed(2);
    };
  }

  const qaEnabledCheckbox = document.getElementById("settings-qa-enabled");
  if (qaEnabledCheckbox) {
    qaEnabledCheckbox.onchange = function() {
      const qaThresholdGroup = document.getElementById("group-qa-threshold");
      if (qaThresholdGroup) {
        qaThresholdGroup.classList.toggle("hidden", !this.checked);
      }
    };
  }

  // Load profile details
  await loadProfileData();
  // Load MCP status
  await loadMcpStatus();
}

async function saveSettingsSilently() {
  try {
    await fetch(`${API_BASE}/api/settings`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(appSettings)
    });
  } catch (err) {
    console.error("Failed to save settings silently:", err);
  }
}

async function loadMcpStatus() {
  const mcpList = document.getElementById("mcp-servers-list");
  if (!mcpList) return;

  try {
    const res = await fetch(`${API_BASE}/api/mcp/status`);
    if (res.ok) {
      const servers = await res.json();
      if (!servers || servers.length === 0) {
        mcpList.innerHTML = `<div class="weak">Brak skonfigurowanych serwerów MCP.</div>`;
        return;
      }

      mcpList.innerHTML = servers.map(srv => {
        const isConnected = srv.status === "Connected";
        const statusClass = isConnected ? "score-high" : "score-low";
        const statusText = isConnected ? "Połączono" : srv.status;
        
        let detailsHtml = "";
        if (isConnected) {
          const toolsListHtml = srv.tools && srv.tools.length > 0
            ? srv.tools.map(t => `
                <div class="mcp-detail-item tool-item" style="cursor: pointer; background: rgba(255,255,255,0.02); border: 1px solid var(--border-color); padding: 6px; border-radius: 6px; margin-bottom: 4px; transition: background 0.2s;" onclick="openCallToolPanel('${srv.name}', '${t.name}', '${(t.description || "").replace(/'/g, "\\'")}')">
                  <strong style="font-size: 12px; color: var(--accent-color);">🛠️ ${t.name}</strong>
                  ${t.description ? `<p style="font-size: 11px; color: var(--text-secondary); margin-top: 2px;">${t.description}</p>` : ""}
                </div>
              `).join("")
            : "<div class='weak' style='padding:4px;'>Brak dostępnych narzędzi.</div>";

          const resourcesListHtml = srv.resources && srv.resources.length > 0
            ? srv.resources.map(r => `
                <div class="mcp-detail-item" style="background: rgba(255,255,255,0.02); border: 1px solid var(--border-color); padding: 6px; border-radius: 6px; margin-bottom: 4px;">
                  <strong style="font-size: 12px; color: var(--text-primary);">📄 ${r.name}</strong>
                  <span class="badge-accent" style="font-size: 9px; margin-left: 4px;">${r.uri}</span>
                  ${r.description ? `<p style="font-size: 11px; color: var(--text-secondary); margin-top: 2px;">${r.description}</p>` : ""}
                </div>
              `).join("")
            : "<div class='weak' style='padding:4px;'>Brak dostępnych zasobów.</div>";

          detailsHtml = `
            <div id="mcp-details-${srv.name}" class="mcp-details-panel hidden" style="margin-top: 10px; border-top: 1px dashed var(--border-color); padding-top: 8px;">
              <div style="margin-bottom: 8px;">
                <strong style="font-size: 11px; color: var(--text-primary);">Dostępne Narzędzia (kliknij, aby przetestować):</strong>
                <div style="display: flex; flex-direction: column; gap: 4px; margin-top: 4px;">${toolsListHtml}</div>
              </div>
              <div>
                <strong style="font-size: 11px; color: var(--text-primary);">Dostępne Zasoby:</strong>
                <div style="display: flex; flex-direction: column; gap: 4px; margin-top: 4px;">${resourcesListHtml}</div>
              </div>
            </div>
          `;
        }

        return `
          <div class="mcp-server-item" style="border: 1px solid var(--border-color); padding: 10px; border-radius: 8px; background: rgba(255,255,255,0.02); margin-bottom: 8px;">
            <div style="display: flex; justify-content: space-between; align-items: center;">
              <div>
                <strong style="font-size: 13px;">${srv.name}</strong>
                <span class="score-badge ${statusClass}" style="font-size: 10px; margin-left: 8px;">${statusText}</span>
              </div>
              <div style="display: flex; gap: 6px;">
                ${isConnected ? `<button class="open-btn" style="font-size: 10px; padding: 2px 6px;" onclick="toggleMcpDetails('${srv.name}')">Szczegóły</button>` : ""}
                <button class="open-btn" style="font-size: 10px; padding: 2px 6px;" onclick="toggleMcpEnabled('${srv.name}')">${srv.enabled ? "Wyłącz" : "Włącz"}</button>
                <button class="open-btn" style="font-size: 10px; padding: 2px 6px; border-color: rgba(244,67,54,0.3); color: var(--error-color);" onclick="deleteMcpServer('${srv.name}')">Usuń</button>
              </div>
            </div>
            <div style="font-size: 10px; color: var(--text-weak); margin-top: 4px;">
              Uruchomienie: <code>${srv.command} ${srv.args.join(" ")}</code>
            </div>
            ${detailsHtml}
          </div>
        `;
      }).join("");
    }
  } catch (err) {
    mcpList.innerHTML = `<div class="weak">Błąd podczas wczytywania statusów MCP.</div>`;
  }
}

window.toggleMcpDetails = function(name) {
  const panel = document.getElementById(`mcp-details-${name}`);
  if (panel) panel.classList.toggle("hidden");
};

window.toggleMcpEnabled = async function(name) {
  if (!appSettings || !appSettings.mcp_servers) return;
  const srv = appSettings.mcp_servers.find(s => s.name === name);
  if (srv) {
    srv.enabled = !srv.enabled;
    await saveSettingsSilently();
    await loadMcpStatus();
  }
};

window.deleteMcpServer = async function(name) {
  if (!appSettings || !appSettings.mcp_servers) return;
  if (confirm(`Czy na pewno chcesz usunąć serwer MCP: ${name}?`)) {
    appSettings.mcp_servers = appSettings.mcp_servers.filter(s => s.name !== name);
    await saveSettingsSilently();
    await loadMcpStatus();
  }
};

window.openCallToolPanel = function(serverName, toolName, description) {
  selectedToolServer = serverName;
  selectedToolName = toolName;
  document.getElementById("mcp-test-tool-title").textContent = `${serverName} -> ${toolName}`;
  document.getElementById("mcp-test-tool-desc").textContent = description || "Brak opisu.";
  document.getElementById("mcp-test-tool-args").value = "{}";
  document.getElementById("mcp-call-tool-panel").classList.remove("hidden");
  document.getElementById("mcp-tool-result-box").classList.add("hidden");
};

// Save settings to API
async function saveSettings() {
  if (!appSettings) appSettings = {};
  
  appSettings.target_model = document.getElementById("settings-model").value;
  appSettings.recommendation_threshold = parseFloat(document.getElementById("settings-rec-threshold").value);
  appSettings.search_threshold = parseFloat(document.getElementById("settings-search-threshold").value);
  appSettings.recommendations_enabled = document.getElementById("settings-rec-enabled").checked;
  appSettings.mmr_enabled = document.getElementById("settings-mmr-enabled").checked;
  appSettings.mmr_lambda = parseFloat(document.getElementById("settings-mmr-lambda").value);
  appSettings.qa_cache_enabled = document.getElementById("settings-qa-enabled").checked;
  appSettings.qa_cache_threshold = parseFloat(document.getElementById("settings-qa-threshold").value);
  appSettings.spd_rag_enabled = document.getElementById("settings-spd-enabled").checked;
  appSettings.hybrid_search_enabled = document.getElementById("settings-hybrid-enabled").checked;

  try {
    const res = await fetch(`${API_BASE}/api/settings`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(appSettings)
    });
    
    if (res.ok) {
      settingsStatusMsg.classList.remove("hidden");
      setTimeout(() => settingsStatusMsg.classList.add("hidden"), 3000);
    } else {
      alert("Failed to save settings.");
    }
  } catch (err) {
    console.error("Save settings error:", err);
  }
}

// Fetch Profile behavorial data
async function loadProfileData() {
  const keywordsCloud = document.getElementById("keywords-cloud");
  const fileUsageList = document.getElementById("file-usage-list");
  
  keywordsCloud.innerHTML = "<div class='weak'>Wczytywanie...</div>";
  fileUsageList.innerHTML = "<div class='weak'>Wczytywanie...</div>";

  try {
    const res = await fetch(`${API_BASE}/profile`);
    if (res.ok) {
      const profile = await res.json();
      
      // Keywords Cloud
      if (profile.semantic_memory && profile.semantic_memory.keywords && Object.keys(profile.semantic_memory.keywords).length > 0) {
        keywordsCloud.innerHTML = Object.entries(profile.semantic_memory.keywords)
          .map(([word, count]) => `<span class="keyword-tag">${word} (${count})</span>`)
          .join("");
      } else {
        keywordsCloud.innerHTML = "<div class='weak'>Brak danych w pamięci semantycznej.</div>";
      }

      // File usage frequency
      if (profile.procedural_memory && profile.procedural_memory.file_frequencies && Object.keys(profile.procedural_memory.file_frequencies).length > 0) {
        const sorted = Object.entries(profile.procedural_memory.file_frequencies)
          .sort((a, b) => b[1] - a[1])
          .slice(0, 5);
        
        const maxFreq = sorted[0][1];
        fileUsageList.innerHTML = sorted.map(([path, count]) => {
          const name = path.split(/[\\/]/).pop();
          const percent = (count / maxFreq) * 100;
          return `
            <div class="file-freq-item">
              <div class="timeline-header">
                <span title="${path}">${name}</span>
                <span class="weak">${count}x</span>
              </div>
              <div class="file-freq-bar-container">
                <div class="file-freq-bar" style="width: ${percent}%"></div>
              </div>
            </div>
          `;
        }).join("");
      } else {
        fileUsageList.innerHTML = "<div class='weak'>Brak zarejestrowanych interakcji w pamięci proceduralnej.</div>";
      }
    } else {
      keywordsCloud.innerHTML = "<div class='weak'>Błąd profilu.</div>";
      fileUsageList.innerHTML = "<div class='weak'>Błąd profilu.</div>";
    }
  } catch (err) {
    keywordsCloud.innerHTML = "<div class='weak'>Brak połączenia z CADA.</div>";
    fileUsageList.innerHTML = "<div class='weak'>Brak połączenia z CADA.</div>";
  }
}

// System status dashboard and interactive model pulling
async function runDashboardChecks() {
  if (isCheckingDashboard) return;
  isCheckingDashboard = true;

  const badgeDaemon = document.getElementById("status-badge-daemon");
  const badgeVfs = document.getElementById("status-badge-vfs");
  const badgeOllama = document.getElementById("status-badge-ollama");
  const badgeModelEmb = document.getElementById("status-badge-model-emb");
  const badgeModelLlm = document.getElementById("status-badge-model-llm");

  const btnPullEmb = document.getElementById("btn-pull-model-emb");
  const btnPullLlm = document.getElementById("btn-pull-model-llm");

  function updateBadge(badge, status, text) {
    if (!badge) return;
    badge.className = "status-badge " + status;
    badge.textContent = text;
  }

  // 1. Daemon check
  let daemonHealthy = false;
  try {
    const res = await fetch(`${API_BASE}/status`);
    if (res.ok) {
      daemonHealthy = true;
    }
  } catch (err) {
    console.warn("Dashboard Daemon check failed:", err);
  }

  if (daemonHealthy) {
    updateBadge(badgeDaemon, "badge-healthy", "Aktywny");
  } else {
    updateBadge(badgeDaemon, "badge-danger", "Brak połączenia");
  }

  // 2. VFS check
  let vfsHealthy = false;
  if (window.__TAURI__ && typeof window.__TAURI__.invoke === "function") {
    try {
      const mounted = await window.__TAURI__.invoke("check_vfs_mounted");
      if (mounted) {
        vfsHealthy = true;
      }
    } catch (err) {
      console.warn("Dashboard VFS check failed:", err);
    }
  } else {
    vfsHealthy = true;
  }

  if (vfsHealthy) {
    updateBadge(badgeVfs, "badge-healthy", "Zamontowany");
  } else {
    updateBadge(badgeVfs, "badge-danger", "Brak");
  }

  // 3. Ollama check
  let ollamaHealthy = false;
  let hasEmbedding = false;
  let hasLlm = false;

  try {
    const res = await fetch(`${API_BASE}/api/check_ollama`);
    if (res.ok) {
      const data = await res.json();
      if (data.running) {
        ollamaHealthy = true;
        if (data.models && Array.isArray(data.models)) {
          for (const name of data.models) {
            if (name.includes("embeddinggemma")) hasEmbedding = true;
            if (name.includes("gemma4")) hasLlm = true;
          }
        }
      }
    }
  } catch (err) {
    console.warn("Dashboard Ollama check failed:", err);
  }

  if (ollamaHealthy) {
    updateBadge(badgeOllama, "badge-healthy", "Uruchomiona");
  } else {
    updateBadge(badgeOllama, "badge-danger", "Nieaktywna");
  }

  // 4. Model checks
  if (!ollamaHealthy) {
    updateBadge(badgeModelEmb, "badge-danger", "Brak usługi");
    updateBadge(badgeModelLlm, "badge-danger", "Brak usługi");
    if (btnPullEmb) btnPullEmb.classList.add("hidden");
    if (btnPullLlm) btnPullLlm.classList.add("hidden");
  } else {
    if (hasEmbedding) {
      updateBadge(badgeModelEmb, "badge-healthy", "Obecny");
      if (btnPullEmb) btnPullEmb.classList.add("hidden");
    } else {
      updateBadge(badgeModelEmb, "badge-danger", "Brak");
      if (btnPullEmb && currentPullingModel !== "embeddinggemma") btnPullEmb.classList.remove("hidden");
    }

    if (hasLlm) {
      updateBadge(badgeModelLlm, "badge-healthy", "Obecny");
      if (btnPullLlm) btnPullLlm.classList.add("hidden");
    } else {
      updateBadge(badgeModelLlm, "badge-danger", "Brak");
      if (btnPullLlm && currentPullingModel !== "gemma4") btnPullLlm.classList.remove("hidden");
    }
  }

  isCheckingDashboard = false;
}

async function pullModel(modelName) {
  if (currentPullingModel) {
    alert("Inny model jest już pobierany.");
    return;
  }
  
  currentPullingModel = modelName;
  
  const btnPullEmb = document.getElementById("btn-pull-model-emb");
  const btnPullLlm = document.getElementById("btn-pull-model-llm");
  if (btnPullEmb) btnPullEmb.classList.add("hidden");
  if (btnPullLlm) btnPullLlm.classList.add("hidden");
  
  const progressContainer = document.getElementById("model-pull-progress-container");
  const progressStatus = document.getElementById("pull-progress-status");
  const progressPercent = document.getElementById("pull-progress-percent");
  const progressBar = document.getElementById("pull-progress-bar");
  
  if (progressContainer) progressContainer.classList.remove("hidden");
  if (progressStatus) progressStatus.textContent = `Rozpoczynanie pobierania ${modelName}...`;
  if (progressPercent) progressPercent.textContent = "0%";
  if (progressBar) {
    progressBar.style.width = "0%";
    progressBar.style.background = "var(--accent-color)";
  }
  
  try {
    const res = await fetch(`${API_BASE}/api/pull_model`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ name: modelName })
    });
    
    if (!res.ok) {
      throw new Error(`Błąd HTTP! Status: ${res.status}`);
    }
    
    const reader = res.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      
      buffer += decoder.decode(value, { stream: true });
      const lines = buffer.split("\n");
      buffer = lines.pop();
      
      for (const line of lines) {
        if (!line.trim()) continue;
        try {
          const data = JSON.parse(line);
          if (data.status) {
            if (progressStatus) progressStatus.textContent = `${data.status}`;
          }
          if (data.completed !== undefined && data.total !== undefined && data.total > 0) {
            const percent = Math.round((data.completed / data.total) * 100);
            if (progressPercent) progressPercent.textContent = `${percent}%`;
            if (progressBar) progressBar.style.width = `${percent}%`;
          }
        } catch (e) {
          console.warn("Failed to parse pull progress line:", line, e);
        }
      }
    }
    
    if (buffer.trim()) {
      try {
        const data = JSON.parse(buffer);
        if (data.status) {
          if (progressStatus) progressStatus.textContent = `${data.status}`;
        }
        if (data.completed !== undefined && data.total !== undefined && data.total > 0) {
          const percent = Math.round((data.completed / data.total) * 100);
          if (progressPercent) progressPercent.textContent = `${percent}%`;
          if (progressBar) progressBar.style.width = `${percent}%`;
        }
      } catch (e) {}
    }
    
    if (progressStatus) progressStatus.textContent = `Model ${modelName} pobrany pomyślnie!`;
    if (progressPercent) progressPercent.textContent = "100%";
    if (progressBar) progressBar.style.width = "100%";
    
    await runDashboardChecks();
    
    setTimeout(() => {
      if (progressContainer) progressContainer.classList.add("hidden");
    }, 3000);
    
  } catch (err) {
    console.error("Failed to pull model:", err);
    if (progressStatus) progressStatus.textContent = `Błąd pobierania: ${err.message}`;
    if (progressPercent) progressPercent.textContent = "Błąd";
    if (progressBar) {
      progressBar.style.width = "100%";
      progressBar.style.background = "var(--error-color)";
    }
  } finally {
    currentPullingModel = null;
    await runDashboardChecks();
  }
}

async function copyRagAnswer() {
  if (!lastRagAnswer) return;
  try {
    await navigator.clipboard.writeText(lastRagAnswer);
    showRagActionStatus("Skopiowano do schowka!");
  } catch (err) {
    console.error("Failed to copy text:", err);
    showRagActionStatus("Błąd kopiowania", true);
  }
}

async function saveRagNote() {
  if (!lastRagAnswer) return;
  showRagActionStatus("Zapisywanie notatki...");
  try {
    const res = await fetch(`${API_BASE}/api/save_note`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ content: lastRagAnswer })
    });
    if (res.ok) {
      const data = await res.json();
      showRagActionStatus("Zapisano notatkę!");
      loadTimeline();
    } else {
      showRagActionStatus("Błąd zapisu notatki", true);
    }
  } catch (err) {
    console.error("Failed to save note:", err);
    showRagActionStatus("Błąd połączenia", true);
  }
}

function showRagActionStatus(msg, isError = false) {
  const statusEl = document.getElementById("rag-action-status");
  if (!statusEl) return;
  statusEl.textContent = msg;
  statusEl.className = isError ? "error-text" : "success-text";
  statusEl.classList.remove("hidden");
  setTimeout(() => {
    statusEl.classList.add("hidden");
  }, 3000);
}

async function populateModelDropdown(currentModel) {
  const modelSelect = document.getElementById("settings-model");
  if (!modelSelect) return;
  
  modelSelect.innerHTML = "";
  
  const currentOpt = document.createElement("option");
  currentOpt.value = currentModel || "gemma4:e2b-it-qat";
  currentOpt.textContent = (currentModel || "gemma4:e2b-it-qat") + " (zapisany)";
  modelSelect.appendChild(currentOpt);
  
  try {
    const res = await fetch(`${API_BASE}/api/check_ollama`);
    if (res.ok) {
      const data = await res.json();
      if (data.running && data.models && Array.isArray(data.models)) {
        // Filter out embedding models
        const llmModels = data.models.filter(m => !m.includes("embedding"));
        
        modelSelect.innerHTML = "";
        
        if (llmModels.length === 0) {
          const noModelsOpt = document.createElement("option");
          noModelsOpt.value = currentModel || "gemma4:e2b-it-qat";
          noModelsOpt.textContent = "Brak modeli LLM w Ollama (użyj statusu, aby pobrać)";
          modelSelect.appendChild(noModelsOpt);
        } else {
          if (currentModel && !llmModels.includes(currentModel)) {
            const opt = document.createElement("option");
            opt.value = currentModel;
            opt.textContent = currentModel + " (niezainstalowany)";
            modelSelect.appendChild(opt);
          }
          
          for (const model of llmModels) {
            const opt = document.createElement("option");
            opt.value = model;
            opt.textContent = model;
            modelSelect.appendChild(opt);
          }
        }
      }
    }
  } catch (err) {
    console.warn("Failed to fetch Ollama models for dropdown:", err);
  }
  
  modelSelect.value = currentModel || "gemma4:e2b-it-qat";
}

// Trigger initialization when DOM is ready
if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", init);
} else {
}

// GUI EXTENSIONS HELPERS
function formatSize(bytes) {
  if (bytes === 0) return '0 B';
  const k = 1024, sizes = ['B', 'KB', 'MB', 'GB'], i = Math.floor(Math.log(bytes) / Math.log(k));
  return parseFloat((bytes / Math.pow(k, i)).toFixed(2)) + ' ' + sizes[i];
}

async function loadVirtualFolders() {
  const folderList = document.getElementById("explorer-folder-list");
  folderList.innerHTML = `<div class="empty-state">Ładowanie...</div>`;
  try {
    const res = await fetch(`${API_BASE}/api/virtual_folders`);
    if (res.ok) {
      const data = await res.json();
      folderList.innerHTML = `<li class="folder-item" onclick="loadFolderFiles('Inbox', this)">📁 Inbox (Bez tagów)</li>`;
      data.folders.forEach(tag => {
        folderList.innerHTML += `<li class="folder-item" onclick="loadFolderFiles('${tag}', this)">📁 ${tag}</li>`;
      });
      loadFolderFiles("Inbox", folderList.firstElementChild);
    }
  } catch(e) {
    folderList.innerHTML = `<div class="empty-state">Błąd ładowania folderów.</div>`;
  }
}

async function loadFolderFiles(tag, element) {
  document.querySelectorAll(".folder-item").forEach(el => el.classList.remove("active"));
  if (element) element.classList.add("active");
  
  const fileList = document.getElementById("explorer-file-list");
  fileList.innerHTML = `<div class="empty-state">Ładowanie plików dla ${tag}...</div>`;
  
  try {
    const res = await fetch(`${API_BASE}/api/folder_files/${tag}`);
    if (res.ok) {
      const files = await res.json();
      if (files.length === 0) {
        fileList.innerHTML = `<div class="empty-state">Brak plików w tym folderze.</div>`;
        return;
      }
      
      fileList.innerHTML = "";
      files.forEach(f => {
        const item = document.createElement("div");
        item.className = "explorer-file-item";
        item.innerHTML = `
          <div class="explorer-file-icon">${f.is_dir ? '📁' : '📄'}</div>
          <div class="explorer-file-info">
            <div class="explorer-file-name">${f.virtual_name || f.path.split('\\\\').pop().split('/').pop()}</div>
            <div class="explorer-file-meta">${formatSize(f.size)} | Tagi: ${f.tags || 'brak'}</div>
          </div>
        `;
        item.onclick = () => {
          fetch(`${API_BASE}/api/open`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ path: f.path })
          });
        };
        fileList.appendChild(item);
      });
    }
  } catch(e) {
    fileList.innerHTML = `<div class="empty-state">Błąd ładowania plików.</div>`;
  }
}

let network = null;
async function loadKnowledgeGraph() {
  const container = document.getElementById("knowledge-graph-container");
  if (!window.vis || !window.vis.Network) {
    document.getElementById("graph-loading").innerText = "Brak biblioteki vis.js";
    return;
  }
  
  document.getElementById("graph-loading").style.display = "block";
  try {
    const res = await fetch(`${API_BASE}/api/knowledge_graph`);
    if (res.ok) {
      const data = await res.json();
      document.getElementById("graph-loading").style.display = "none";
      
      const nodesData = data.nodes.map(n => ({
        id: n.id,
        label: n.label,
        group: n.group,
        shape: n.group === 'tag' ? 'ellipse' : 'box',
        color: n.group === 'tag' ? '#4CAF50' : '#2196F3',
        font: { color: 'white' }
      }));
      
      const graphData = {
        nodes: new vis.DataSet(nodesData),
        edges: new vis.DataSet(data.edges)
      };
      const options = {
        physics: {
          stabilization: true,
          barnesHut: { gravitationalConstant: -2000, springConstant: 0.04 }
        },
        interaction: { hover: true }
      };
      if (network) network.destroy();
      network = new vis.Network(container, graphData, options);
    }
  } catch(e) {
    document.getElementById("graph-loading").innerText = "Błąd ładowania grafu.";
  }
}

let currentAgentActions = [];

async function executeAgentPropose(query) {
  const container = document.getElementById("agent-proposal-container");
  const list = document.getElementById("agent-proposal-list");
  container.classList.remove("hidden");
  list.innerHTML = `<div class="spinner" style="display:inline-block; vertical-align:middle; width:16px; height:16px; margin-right:8px;"></div> <span class="weak">Generowanie operacji JSON...</span>`;
  
  document.getElementById("btn-agent-execute").disabled = true;
  document.getElementById("btn-agent-cancel").disabled = false;
  
  try {
    const res = await fetch(`${API_BASE}/api/agent_propose`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ query })
    });
    
    if (res.ok) {
      const data = await res.json();
      currentAgentActions = data.actions;
      if (currentAgentActions.length === 0) {
        list.innerHTML = `<span class="weak">Agent nie zaproponował żadnych operacji.</span>`;
        return;
      }
      
      let html = `<table style="width:100%; border-collapse: collapse; font-size:13px; text-align:left;">`;
      html += `<tr style="border-bottom: 1px solid rgba(255,255,255,0.1);"><th style="padding: 4px;">Akcja</th><th style="padding: 4px;">ID</th><th style="padding: 4px;">Szczegóły</th></tr>`;
      
      currentAgentActions.forEach(a => {
        let details = "";
        if (a.action === "rename") details = `<b>${a.old_name || "Plik"}</b> -> <b style="color:#4CAF50">${a.new_name}</b>`;
        else if (a.action === "delete") details = `<b style="color:#F44336">Usuń: ${a.old_name || "Plik"}</b>`;
        else if (a.action === "tag") details = `<b>${a.old_name || "Plik"}</b> -> Tag: <b style="color:#2196F3">${a.new_tag}</b>`;
        else details = `<b>${a.old_name || "Plik"}</b>`;
        
        html += `<tr style="border-bottom: 1px solid rgba(255,255,255,0.05);"><td style="padding: 4px;">${a.action.toUpperCase()}</td><td style="padding: 4px;">${a.id}</td><td style="padding: 4px;">${details}</td></tr>`;
      });
      html += `</table>`;
      list.innerHTML = html;
      document.getElementById("btn-agent-execute").disabled = false;
    } else {
      list.innerHTML = `<span style="color:#F44336">Błąd modelu AI lub API.</span>`;
    }
  } catch (err) {
    list.innerHTML = `<span style="color:#F44336">Wystąpił błąd podczas komunikacji z demonem.</span>`;
  }
}

document.getElementById("btn-agent-cancel").addEventListener("click", () => {
  document.getElementById("agent-proposal-container").classList.add("hidden");
  currentAgentActions = [];
});

document.getElementById("btn-agent-execute").addEventListener("click", async () => {
  const list = document.getElementById("agent-proposal-list");
  if (currentAgentActions.length === 0) return;
  
  document.getElementById("btn-agent-execute").disabled = true;
  document.getElementById("btn-agent-cancel").disabled = true;
  list.innerHTML = `<div class="spinner" style="display:inline-block; vertical-align:middle; width:16px; height:16px; margin-right:8px;"></div> <span class="weak">Wykonywanie operacji na plikach...</span>`;
  
  try {
    const res = await fetch(`${API_BASE}/api/agent_execute`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ actions: currentAgentActions })
    });
    
    if (res.ok) {
      list.innerHTML = `<span style="color:#4CAF50">✔ Operacje zakończone sukcesem! Zmiany są już na Wirtualnym Dysku.</span>`;
      setTimeout(() => {
        document.getElementById("agent-proposal-container").classList.add("hidden");
        // reload search or folder if needed
      }, 3000);
    } else {
      list.innerHTML = `<span style="color:#F44336">Błąd podczas modyfikacji plików.</span>`;
      document.getElementById("btn-agent-cancel").disabled = false;
    }
  } catch (err) {
    list.innerHTML = `<span style="color:#F44336">Wystąpił błąd sieci.</span>`;
    document.getElementById("btn-agent-cancel").disabled = false;
  }
});
