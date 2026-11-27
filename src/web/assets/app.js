/**
 * Dashboard entrypoint & client state orchestration for saniwalens web.
 */

import {
  ApiError,
  exchangeCode,
  extractAndScrubExchangeCode,
  fetchDoctor,
  fetchInventory,
  fetchMeta,
  fetchOverhead,
  fetchWaste,
  hasSessionToken,
  parseExchangeInput,
} from "/assets/api.js";
import { t } from "/assets/i18n.js";
import {
  closeGlossaryPopover,
  renderAuthGate,
  renderDashboard,
} from "/assets/views.js";

const root = document.getElementById("app");

const state = {
  lang: inferBrowserLanguage(),
  meta: null,
  doctor: null,
  overhead: null,
  waste: null,
  inventory: null,
  loading: false,
  errorMsg: null,
  authError: null,
  selectedKey: null,
  explorerTab: "waste",
  filter: {
    harness: "",
    scope: "",
    windowPreset: "all",
    since: "",
    until: "",
  },
  tableFilter: {
    search: "",
    kind: "",
    status: "",
    sortBy: null,
    sortDir: "desc",
  },
};

let activeController = null;
let requestSeq = 0;

function inferBrowserLanguage() {
  const nav = (navigator.language || "").toLowerCase();
  return nav.startsWith("ja") ? "ja" : "en";
}

function rerender() {
  document.documentElement.lang = state.lang;
  if (!hasSessionToken()) {
    renderAuthGate(root, {
      lang: state.lang,
      errorMsg: state.authError,
      onSubmitCode: handleManualAuth,
    });
    return;
  }
  renderDashboard(root, state, actions);
}

async function handleManualAuth(rawInput) {
  const code = parseExchangeInput(rawInput);
  if (!code) {
    state.authError = t(state.lang, "auth.invalid");
    rerender();
    return;
  }
  try {
    await exchangeCode(code);
    state.authError = null;
    await initializeSession();
  } catch (err) {
    state.authError =
      err instanceof ApiError && err.status === 401
        ? t(state.lang, "auth.rejected")
        : err.message;
    rerender();
  }
}

async function initializeSession() {
  state.loading = true;
  state.errorMsg = null;
  rerender();
  try {
    const meta = await fetchMeta(state.filter.harness || undefined);
    state.meta = meta;
    state.filter.harness = meta.harness;
    if (meta.language === "en" || meta.language === "ja") {
      state.lang = meta.language;
    }
    await loadAllViews();
  } catch (err) {
    handleError(err);
  }
}

async function loadAllViews() {
  if (activeController) {
    activeController.abort();
  }
  const controller = new AbortController();
  activeController = controller;
  const seq = ++requestSeq;

  state.loading = true;
  state.errorMsg = null;
  rerender();

  try {
    const [meta, doctor, overhead, waste, inventory] = await Promise.all([
      fetchMeta(state.filter.harness || undefined, controller.signal),
      fetchDoctor(state.filter, controller.signal),
      fetchOverhead(state.filter, controller.signal),
      fetchWaste(state.filter, controller.signal),
      fetchInventory(state.filter, controller.signal),
    ]);
    if (seq !== requestSeq) return;
    state.meta = meta;
    state.doctor = doctor;
    state.overhead = overhead;
    state.waste = waste;
    state.inventory = inventory;
    state.loading = false;
    state.errorMsg = null;

    if (waste && Array.isArray(waste.wedges) && waste.wedges.length === 0 && state.explorerTab === "waste") {
      state.explorerTab = "inventory";
    }
    rerender();
  } catch (err) {
    if (err && err.name === "AbortError") return;
    if (seq !== requestSeq) return;
    handleError(err);
  }
}

function handleError(err) {
  state.loading = false;
  if (err instanceof ApiError && err.status === 401) {
    state.authError = t(state.lang, "auth.rejected");
    rerender();
    return;
  }
  if (err instanceof ApiError && err.status === 409) {
    state.errorMsg = t(state.lang, "error.conflict");
  } else {
    state.errorMsg = err && err.message ? err.message : String(err);
  }
  rerender();
}

const actions = {
  onHarnessChange(harness) {
    state.filter.harness = harness;
    state.filter.scope = "";
    state.tableFilter.kind = "";
    state.selectedKey = null;
    loadAllViews();
  },
  onScopeChange(scope) {
    state.filter.scope = scope;
    state.selectedKey = null;
    loadAllViews();
  },
  onWindowPresetChange(preset) {
    state.filter.windowPreset = preset;
    if (preset !== "custom" || state.filter.since || state.filter.until) {
      loadAllViews();
    } else {
      rerender();
    }
  },
  onCustomDatesChange(since, until) {
    state.filter.since = since;
    state.filter.until = until;
    if (since && until && since > until) {
      state.filter.until = since;
    }
    loadAllViews();
  },
  onLanguageChange(lang) {
    if (state.lang === lang) return;
    state.lang = lang;
    rerender();
  },
  onTabChange(tab) {
    state.explorerTab = tab;
    rerender();
  },
  onReload() {
    loadAllViews();
  },
};

document.addEventListener("click", (ev) => {
  if (!ev.target.closest(".glossary-popover") && !ev.target.closest(".glossary-btn")) {
    closeGlossaryPopover();
  }
});

document.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape") {
    closeGlossaryPopover();
  }
});

async function boot() {
  const code = extractAndScrubExchangeCode();
  if (code) {
    try {
      await exchangeCode(code);
      await initializeSession();
      return;
    } catch (err) {
      state.authError =
        err instanceof ApiError && err.status === 401
          ? t(state.lang, "auth.rejected")
          : err.message;
    }
  }
  rerender();
}

boot();
