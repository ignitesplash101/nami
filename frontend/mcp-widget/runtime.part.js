(function() {
  "use strict";
  let currentSpecs = [];
  let activeSpecIdx = 0;
  let currentSpec = null;
  let currentComparison = null;
  let lastVerification = null;
  let currentAnalysisId = null;
  let openInNamiUrl = null;
  let selectedItem = null;
  let showTable = false;
  let showInteraction = false;
  let showMathDrawer = false;
  let showLimitsForm = false;
  let showMultiTestPreview = false;
  let selectedBoundSide = null;
  let previewSizeVal = null;
  let lastSizingKey = null;
  let hostCallSeq = 0;
  let previewDebounceTimer = null;
  const widgetTabId = "wtab_" + Math.random().toString(36).slice(2, 10);
  let focusedPairLabel = null;
  let multiSubView = "matrix";
  let isFullscreen = false;
  let nextRpcId = 1;
  const pendingRpc = new Map();

  function esc(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function isLightTheme() {
    return document.documentElement.getAttribute("data-theme") === "light";
  }

  function sendRpc(method, params) {
    const id = nextRpcId++;
    return new Promise((resolve, reject) => {
      pendingRpc.set(id, { resolve, reject });
      try {
        window.parent.postMessage({ jsonrpc: "2.0", id, method, params: params || {} }, "*");
      } catch (e) {
        pendingRpc.delete(id);
        reject(e);
      }
      setTimeout(() => {
        if (pendingRpc.has(id)) {
          pendingRpc.delete(id);
          reject(new Error("RPC timeout: " + method));
        }
      }, 15000);
    });
  }

  function sendNotify(method, params) {
    try {
      window.parent.postMessage({ jsonrpc: "2.0", method, params: params || {} }, "*");
    } catch (_) {}
  }

  function reportSize() {
    const h = Math.ceil(document.documentElement.scrollHeight);
    sendNotify("ui/notifications/size-changed", { height: h });
  }

  function applyTheme(theme) {
    if (theme === "light" || theme === "dark") {
      document.documentElement.setAttribute("data-theme", theme);
      if (currentSpec) renderAll();
    }
  }

  async function callHostTool(name, args) {
    const mySeq = ++hostCallSeq;
    setStatus("Calling " + name + "...");
    try {
      if (window.openai && typeof window.openai.callTool === "function") {
        const res = await window.openai.callTool(name, args);
        if (mySeq !== hostCallSeq) return res;
        ingestToolResult(res);
        setStatus("Updated via " + name);
        return res;
      }
      const res = await sendRpc("tools/call", { name, arguments: args });
      if (mySeq !== hostCallSeq) return res;
      ingestToolResult(res);
      setStatus("Updated via " + name);
      return res;
    } catch (err) {
      if (mySeq !== hostCallSeq) return null;
      setStatus("Action note: " + (err && err.message ? err.message : String(err)));
      return null;
    }
  }

  async function sendFollowUp(text) {
    try {
      if (window.openai && typeof window.openai.sendFollowUpMessage === "function") {
        await window.openai.sendFollowUpMessage({ prompt: text });
        return;
      }
      await sendRpc("ui/message", {
        role: "user",
        content: [{ type: "text", text }]
      });
    } catch (_) {}
  }

  function setStatus(msg) {
    const el = document.getElementById("status-line");
    if (el) el.textContent = msg || "";
  }

  // Tool text is plain Markdown: escape it first, then allow only bold, code and line breaks.
  function markdownToHtml(md) {
    return String(md).trim().split(/\n{2,}/).map((block) => {
      const lines = block.split("\n").map((line) =>
        esc(line.replace(/^#{1,6}\s+/, "").replace(/^\s*[-*]\s+/, "• "))
          .replace(/\*\*(.+?)\*\*/g, "<strong>$1</strong>")
          .replace(/`([^`]+)`/g, "<code>$1</code>")
      );
      return "<p>" + lines.join("<br>") + "</p>";
    }).join("");
  }

  function answerText(payload, sc) {
    if (payload.isError || (sc && (sc.answer_markdown || sc.cost_quote))) {
      const blocks = Array.isArray(payload.content) ? payload.content : [];
      const text = blocks.filter((b) => b && b.type === "text" && b.text).map((b) => b.text).join("\n\n");
      return (sc && sc.answer_markdown) || text;
    }
    return "";
  }

  // The host shows the model a button's result only as data, so the answer must appear here.
  function showAnswer(payload, sc) {
    const text = answerText(payload, sc);
    const box = document.getElementById("answer-box");
    box.innerHTML = text ? markdownToHtml(text) : "";
    box.classList.toggle("hidden", !text);
    document.getElementById("app").classList.toggle("no-chart", !currentSpec);
    if (!currentSpec) {
      document.getElementById("chart-subtitle").textContent = "This result has no chart.";
    }
    reportSize();
  }

  function ingestToolResult(payload) {
    if (!payload || typeof payload !== "object") return;
    applyToolResult(payload);
    showAnswer(payload, payload.structuredContent || payload.structured_content || null);
  }

  function applyToolResult(payload) {
    const meta = payload._meta || payload.meta || (window.openai && window.openai.toolResponseMetadata) || null;
    const sc = payload.structuredContent || payload.structured_content || payload;
    if (sc && sc.analysis_id) currentAnalysisId = sc.analysis_id;
    const specs = (meta && Array.isArray(meta.chart_specs) && meta.chart_specs.length)
      ? meta.chart_specs
      : ((meta && meta.chart_spec) ? [meta.chart_spec] : ((sc && sc.chart_spec) ? [sc.chart_spec] : ((sc && sc.spec_version) ? [sc] : [])));
    if (meta && meta.theme) applyTheme(meta.theme);
    if (meta && meta.open_in_nami_url) openInNamiUrl = meta.open_in_nami_url;
    else if (sc && sc.deep_link_url) openInNamiUrl = sc.deep_link_url;
    else if (specs[0] && specs[0].deep_link_path) openInNamiUrl = specs[0].deep_link_path;

    // Surface scoped lock-override confirmation cleanly if returned by branch_from_cell
    if (sc && sc.requires_scoped_unlock && Array.isArray(sc.locked_axes_blocked) && sc.cell) {
      setStatus("Locked axis blocked: " + sc.locked_axes_blocked.join(", ") + ". Click 'Branch from cell' again to confirm scoped override.");
      if (selectedItem) {
        selectedItem.pendingUnlock = sc.locked_axes_blocked;
      }
      return;
    }

    if (meta && meta.comparison) currentComparison = meta.comparison;
    else if (sc && sc.new_comparison && sc.new_comparison.comparison_id) currentComparison = sc.new_comparison;
    else if (sc && sc.comparison && sc.comparison.comparison_id) currentComparison = sc.comparison;
    else if (sc && sc.comparison_id) currentComparison = sc;
    else if (specs[0] && !specs[0].comparison_bridge) currentComparison = null;

    if (sc && (sc.verification_status || (Array.isArray(sc.predicted_vs_actual) && sc.predicted_vs_actual.length))) {
      lastVerification = {
        verification_status: sc.verification_status || "unverified_legacy",
        verification_summary: sc.verification_summary || sc.summary_markdown || "",
        predicted_vs_actual: Array.isArray(sc.predicted_vs_actual) ? sc.predicted_vs_actual : [],
        partial_failures: Array.isArray(sc.partial_failures) ? sc.partial_failures : [],
        original_comparison_id: sc.original_comparison_id || null,
        currency: (sc.new_comparison && sc.new_comparison.reporting_currency) || sc.reporting_currency || (specs[0] && specs[0].reporting_currency) || null
      };
    } else if (currentComparison && currentComparison.verification_report) {
      lastVerification = currentComparison.verification_report;
    } else if (currentComparison && currentComparison.position_sizing) {
      lastVerification = null;
    }

    if (specs.length) {
      currentSpecs = specs;
      activeSpecIdx = 0;
      currentSpec = specs[0];
      selectedItem = null;
      renderAll();
    } else if (sc && sc.new_comparison && sc.new_comparison.chart) {
      currentSpecs = [sc.new_comparison.chart];
      activeSpecIdx = 0;
      currentSpec = sc.new_comparison.chart;
      selectedItem = null;
      renderAll();
    } else if (lastVerification && currentSpec) {
      renderAll();
    }
  }

  function buildSelectionContext(item) {
    if (!currentSpec || !item) return undefined;
    const br = currentSpec.comparison_bridge || null;
    return {
      analysis_id: currentAnalysisId || undefined,
      run_id: currentSpec.run_id,
      chart_id: currentSpec.chart_id,
      chart_version: currentSpec.chart_version || 1,
      mark_type: item.kind,
      mark_id: item.id || (item.row != null ? ("cell_" + item.row + "_" + item.col) : undefined),
      row_idx: item.row != null ? item.row : undefined,
      col_idx: item.col != null ? item.col : undefined,
      x_factor: item.xf || undefined,
      x_shock_native: item.xv != null ? item.xv : undefined,
      y_factor: item.yf || undefined,
      y_shock_native: item.yv != null ? item.yv : undefined,
      comparison_id: br ? br.comparison_id : (currentComparison ? currentComparison.comparison_id : undefined),
      baseline_run_id: br ? br.baseline_run_id : (currentComparison ? currentComparison.baseline_run_id : undefined),
      target_run_id: br ? br.target_run_id : (currentComparison ? currentComparison.target_run_id : undefined)
    };
  }

  function updateSelection(item) {
    selectedItem = item;
    const bar = document.getElementById("selection-bar");
    const txt = document.getElementById("selection-text");
    const drv = document.getElementById("selection-drivers");
    const branchBtn = document.getElementById("btn-branch-cell");
    const explainBtn = document.getElementById("btn-explain-sel");
    if (!item) {
      bar.classList.add("hidden");
      return;
    }
    bar.classList.remove("hidden");
    txt.textContent = item.summary;
    if (item.driversText) {
      drv.textContent = item.driversText;
      drv.classList.remove("hidden");
    } else {
      drv.classList.add("hidden");
    }
    if (item.kind === "comparison_delta_bar" && item.contrarian) {
      explainBtn.textContent = "Why did " + (item.label || item.id) + " move opposite? ($0)";
    } else {
      explainBtn.textContent = "Explain ($0)";
    }
    if (item.kind === "heatmap_cell") {
      branchBtn.classList.remove("hidden");
      branchBtn.textContent = item.pendingUnlock ? ("Confirm unlock (" + item.pendingUnlock.join(",") + ") & Branch") : "Branch from cell";
    } else {
      branchBtn.classList.add("hidden");
    }

    // Highlight selected mark cleanly
    document.querySelectorAll(".mark[aria-selected='true']").forEach((el) => el.setAttribute("aria-selected", "false"));
    if (item.domEl) item.domEl.setAttribute("aria-selected", "true");

    sendRpc("ui/update-model-context", {
      content: [{
        type: "text",
        text: "Typed selection_context (read-only): " + JSON.stringify(buildSelectionContext(item))
      }]
    }).catch(() => {});
    reportSize();
  }

  function ccySym(ccy) {
    const c = (ccy || "USD").toUpperCase();
    return c === "JPY" ? "¥"
      : c === "SGD" ? "S$"
      : c === "HKD" ? "HK$"
      : c === "EUR" ? "€"
      : c === "GBP" ? "£"
      : c === "CAD" ? "C$"
      : c === "AUD" ? "A$"
      : c === "CHF" ? "CHF "
      : "$";
  }

  function fmtShort(val, ccy) {
    const sym = ccySym(ccy);
    const s = val < 0 ? "-" : val > 0 ? "+" : "";
    const a = Math.abs(val);
    if (a >= 1e6) return s + sym + (a / 1e6).toFixed(2) + "M";
    if (a >= 1e3) return s + sym + (a / 1e3).toFixed(1) + "k";
    return s + sym + a.toFixed(ccy === "JPY" ? 0 : 2);
  }

  /**
   * Adaptive heatmap cell color & AA-contrast foreground text for BOTH dark and light themes.
   * Guarantees crisp white text on dark/saturated crimson or emerald cells (NEVER dark text on dark red!).
   */
  function heatmapCellPalette(pnlPct, maxAbs) {
    const ratio = Math.min(1, Math.abs(pnlPct) / Math.max(0.02, maxAbs));
    const light = isLightTheme();
    if (pnlPct < -1e-6) {
      // Loss ramp: pale rose -> rich crimson
      const r = light ? Math.round(254 - ratio * 101) : Math.round(62 + ratio * 158);
      const g = light ? Math.round(226 - ratio * 199) : Math.round(28 + ratio * 10);
      const b = light ? Math.round(226 - ratio * 199) : Math.round(32 + ratio * 12);
      const lum = (0.299 * r + 0.587 * g + 0.114 * b) / 255;
      return {
        fill: "rgb(" + r + "," + g + "," + b + ")",
        fg: lum < 0.54 ? "#ffffff" : "#0f172a"
      };
    } else if (pnlPct > 1e-6) {
      // Gain ramp: pale mint -> deep emerald
      const r = light ? Math.round(220 - ratio * 204) : Math.round(20 + ratio * 8);
      const g = light ? Math.round(252 - ratio * 124) : Math.round(58 + ratio * 98);
      const b = light ? Math.round(231 - ratio * 149) : Math.round(48 + ratio * 66);
      const lum = (0.299 * r + 0.587 * g + 0.114 * b) / 255;
      return {
        fill: "rgb(" + r + "," + g + "," + b + ")",
        fg: lum < 0.54 ? "#ffffff" : "#0f172a"
      };
    }
    return {
      fill: light ? "#e2e8f0" : "#1f2933",
      fg: light ? "#0f172a" : "#eef2f6"
    };
  }

  function cleanZero(v) {
    return Math.abs(v) < 1e-9 ? 0 : v;
  }

  function fmtExact(val, ccy) {
    const v = cleanZero(val);
    const sym = ccy === "JPY" ? "¥"
      : ccy === "SGD" ? "S$"
      : ccy === "HKD" ? "HK$"
      : ccy === "EUR" ? "€"
      : ccy === "GBP" ? "£"
      : ccy === "CAD" ? "C$"
      : ccy === "AUD" ? "A$"
      : ccy === "CHF" ? "CHF "
      : "$";
    const s = v < 0 ? "-" : v > 0 ? "+" : "";
    const a = Math.abs(v);
    return s + sym + a.toLocaleString("en-US", {
      minimumFractionDigits: ccy === "JPY" ? 0 : 2,
      maximumFractionDigits: ccy === "JPY" ? 0 : 2
    });
  }

