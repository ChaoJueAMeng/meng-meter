function api() {
  return window.__TAURI__;
}

function normalizeKeepDays(value) {
  if (value === null || value === undefined || value === "") return 7;
  const days = Number(value);
  return days === 0 || days === 30 || days === 365 ? days : 7;
}

function readForm() {
  return {
    configured: true,
    autostart: document.getElementById("autostart").checked,
    floating: document.getElementById("floating").checked,
    showFps: document.getElementById("showFps").checked,
    taskbarTemp: document.getElementById("taskbarTemp").checked,
    taskbarGpu: document.getElementById("taskbarGpu").checked,
    gpuId: document.getElementById("gpuId").value,
    overlayLocked: document.getElementById("overlayLocked").checked,
    overlayVisible: document.getElementById("overlayVisible").checked,
    overlayCpu: document.getElementById("overlayCpu").checked,
    overlayGpu: document.getElementById("overlayGpu").checked,
    overlayFps: document.getElementById("overlayFps").checked,
    logEnabled: document.getElementById("logEnabled").checked,
    logKeepDays: normalizeKeepDays(document.getElementById("logKeepDays").value),
  };
}

let lastGpuSignature = "";

function fillGpus(gpus, selected) {
  const select = document.getElementById("gpuId");
  const list = Array.isArray(gpus) ? gpus : [];
  const hasSaved = Boolean(selected && !list.some((gpu) => gpu.id === selected));
  const signature = JSON.stringify([
    list.map((gpu) => [gpu.id, gpu.name, Boolean(gpu.discrete)]),
    hasSaved ? selected : "",
  ]);

  if (signature !== lastGpuSignature) {
    select.replaceChildren();
    const auto = document.createElement("option");
    auto.value = "";
    auto.textContent = "自动（独显）";
    select.appendChild(auto);
    for (const gpu of list) {
      const opt = document.createElement("option");
      opt.value = gpu.id;
      opt.textContent = gpu.discrete ? gpu.name : `${gpu.name}（核显）`;
      select.appendChild(opt);
    }
    if (hasSaved) {
      const kept = document.createElement("option");
      kept.value = selected;
      kept.textContent = "已保存的显卡";
      select.appendChild(kept);
    }
    lastGpuSignature = signature;
  }
  select.value = selected || "";
}

function setHero(configured) {
  const first = !configured;
  document.getElementById("kicker").textContent = first
    ? "第一次打开，选择要启用的功能"
    : "选择要启用的功能";
  const doneBtn = document.getElementById("done");
  doneBtn.textContent = first ? "开始使用" : "确定";
  doneBtn.disabled = false;
}

let statusTimer = 0;

function showStatus(message, tone = "error") {
  const el = document.getElementById("status");
  if (!el) return;
  clearTimeout(statusTimer);
  if (!message) {
    el.hidden = true;
    el.textContent = "";
    el.className = "status";
    return;
  }
  el.textContent = message;
  el.className = `status is-${tone}`;
  el.hidden = false;
  statusTimer = setTimeout(() => {
    el.hidden = true;
  }, 4500);
}

function formatError(err, fallback) {
  if (typeof err === "string" && err.trim()) return err.trim();
  if (err && typeof err.message === "string" && err.message.trim()) return err.message.trim();
  return fallback;
}

function syncDependent() {
  const floatingOn = document.getElementById("floating").checked;
  const fps = document.getElementById("showFps");
  const fpsRow = document.getElementById("fpsRow");
  fps.disabled = !floatingOn;
  fpsRow.classList.toggle("is-disabled", !floatingOn);

  const overlayOn = document.getElementById("overlayVisible").checked;
  const overlayChips = document.getElementById("overlayChips");
  const overlayLockRow = document.getElementById("overlayLockRow");
  const overlayLocked = document.getElementById("overlayLocked");
  for (const id of ["overlayCpu", "overlayGpu", "overlayFps"]) {
    document.getElementById(id).disabled = !overlayOn;
  }
  overlayLocked.disabled = !overlayOn;
  overlayChips.classList.toggle("is-disabled", !overlayOn);
  overlayLockRow.classList.toggle("is-disabled", !overlayOn);

  const logOn = document.getElementById("logEnabled").checked;
  const keep = document.getElementById("logKeepDays");
  const keepRow = document.getElementById("logKeepRow");
  const keepHint = document.getElementById("logKeepHint");
  keep.disabled = !logOn;
  keepRow.classList.toggle("is-disabled", !logOn);
  if (keepHint) {
    keepHint.textContent =
      normalizeKeepDays(keep.value) === 0 ? "永久保留，不自动删除" : "过期日志自动删除";
  }
}

function fillForm(settings, gpus) {
  document.getElementById("autostart").checked = Boolean(settings.autostart);
  document.getElementById("floating").checked = settings.floating !== false;
  document.getElementById("showFps").checked = settings.showFps !== false;
  document.getElementById("taskbarTemp").checked = settings.taskbarTemp !== false;
  document.getElementById("taskbarGpu").checked = settings.taskbarGpu !== false;
  document.getElementById("overlayCpu").checked = Boolean(settings.overlayCpu);
  document.getElementById("overlayGpu").checked = Boolean(settings.overlayGpu);
  document.getElementById("overlayFps").checked = Boolean(settings.overlayFps);
  document.getElementById("overlayLocked").checked = settings.overlayLocked !== false;
  document.getElementById("overlayVisible").checked = settings.overlayVisible !== false;
  document.getElementById("logEnabled").checked = settings.logEnabled !== false;
  document.getElementById("logKeepDays").value = String(normalizeKeepDays(settings.logKeepDays));
  fillGpus(gpus, settings.gpuId || "");
  setHero(Boolean(settings.configured));
  syncDependent();
}

async function boot() {
  while (!api()) {
    await new Promise((r) => setTimeout(r, 20));
  }

  const { invoke } = api().core;
  const { listen } = api().event;
  const doneBtn = document.getElementById("done");
  const fpsHintEl = document.getElementById("fpsHint");
  let gpus = [];
  let lastGpuFetchedAt = 0;
  let configured = false;
  let applying = false;
  let persistBusy = false;
  let persistAgain = false;
  let persistChain = Promise.resolve();

  async function refreshFpsHint() {
    if (!fpsHintEl) return;
    try {
      const status = await invoke("get_fps_status");
      if (status === "permissionDenied") {
        fpsHintEl.textContent = "无 ETW 权限：需管理员或加入 Performance Log Users 组";
        fpsHintEl.classList.add("is-warn");
      } else {
        fpsHintEl.textContent = "出现在悬浮球中间";
        fpsHintEl.classList.remove("is-warn");
      }
    } catch (err) {
      console.error(err);
    }
  }

  function persist() {
    if (applying) return persistChain;
    persistAgain = true;
    if (persistBusy) return persistChain;
    persistBusy = true;
    persistChain = (async () => {
      while (persistAgain) {
        persistAgain = false;
        try {
          const saved = await invoke("save_settings", { settings: readForm() });
          configured = Boolean(saved?.configured);
          setHero(configured);
          setTimeout(refreshFpsHint, 350);
        } catch (err) {
          console.error(err);
          showStatus(formatError(err, "保存设置失败"), "error");
          await reload(false);
          break;
        }
      }
      persistBusy = false;
    })();
    return persistChain;
  }

  async function reload(refreshGpus = true) {
    applying = true;
    try {
      const now = Date.now();
      if (refreshGpus && (gpus.length === 0 || now - lastGpuFetchedAt > 10_000)) {
        try {
          gpus = await invoke("list_gpus");
          lastGpuFetchedAt = now;
        } catch (err) {
          console.error(err);
          gpus = [];
        }
      }
      try {
        const settings = await invoke("get_settings");
        fillForm(settings, gpus);
        configured = Boolean(settings.configured);
      } catch (err) {
        console.error(err);
        showStatus(formatError(err, "读取设置失败"), "error");
      }
    } finally {
      applying = false;
    }
    await refreshFpsHint();
  }

  await listen("fps-display", (event) => {
    applying = true;
    document.getElementById("showFps").checked = Boolean(event.payload);
    syncDependent();
    applying = false;
  });
  await listen("overlay-lock", (event) => {
    applying = true;
    document.getElementById("overlayLocked").checked = Boolean(event.payload);
    applying = false;
  });
  await listen("overlay-visible", (event) => {
    applying = true;
    document.getElementById("overlayVisible").checked = Boolean(event.payload);
    syncDependent();
    applying = false;
  });
  await listen("overlay-shown", (event) => {
    const kind = event.payload?.kind;
    const id = { cpu: "overlayCpu", gpu: "overlayGpu", fps: "overlayFps" }[kind];
    if (!id) return;
    applying = true;
    document.getElementById(id).checked = Boolean(event.payload.shown);
    applying = false;
  });

  await reload(true);

  for (const id of [
    "autostart",
    "floating",
    "showFps",
    "taskbarTemp",
    "taskbarGpu",
    "gpuId",
    "overlayCpu",
    "overlayGpu",
    "overlayFps",
    "overlayLocked",
    "overlayVisible",
    "logEnabled",
    "logKeepDays",
  ]) {
    document.getElementById(id).addEventListener("change", () => {
      syncDependent();
      persist();
    });
  }

  syncDependent();

  document.getElementById("openLogDir").addEventListener("click", async () => {
    try {
      await invoke("open_log_dir");
    } catch (err) {
      console.error(err);
      showStatus(formatError(err, "无法打开日志文件夹"), "error");
    }
  });

  document.getElementById("resetLayout").addEventListener("click", async () => {
    try {
      await invoke("reset_layout");
      showStatus("已重置悬浮球与悬浮组件位置", "ok");
    } catch (err) {
      console.error(err);
      showStatus(formatError(err, "重置位置失败"), "error");
    }
  });

  document.addEventListener("contextmenu", (event) => event.preventDefault());
  window.addEventListener("focus", () => {
    if (persistBusy || persistAgain) return;
    reload(true);
  });

  doneBtn.addEventListener("click", async () => {
    if (!configured) {
      doneBtn.disabled = true;
      try {
        await persist();
      } finally {
        doneBtn.disabled = false;
      }
      if (!configured) return;
    }
    try {
      await invoke("close_settings");
    } catch (err) {
      console.error(err);
    }
  });
}

syncDependent();
document.getElementById("floating").addEventListener("change", syncDependent);
document.getElementById("overlayVisible").addEventListener("change", syncDependent);
document.getElementById("logEnabled").addEventListener("change", syncDependent);
document.getElementById("logKeepDays").addEventListener("change", syncDependent);
boot();
