const RING_C = 2 * Math.PI * 22;

function colorFor(percent) {
  if (percent < 50) return "#22c55e";
  if (percent < 80) return "#f59e0b";
  return "#ef4444";
}

function colorForFps(fps) {
  if (fps < 1) return "#a8a29e";
  if (fps < 30) return "#ef4444";
  if (fps < 60) return "#f59e0b";
  return "#22c55e";
}

function colorForTemp(celsius) {
  if (celsius < 90) return "#22c55e";
  if (celsius <= 95) return "#f59e0b";
  return "#ef4444";
}

function formatSpeed(bps) {
  const n = Number.isFinite(bps) ? Math.max(0, bps) : 0;
  if (n < 1000) return `${n.toFixed(0)}B/s`;
  if (n < 1000 * 1000) return `${(n / 1000).toFixed(1)}K/s`;
  if (n < 1000 * 1000 * 1000) return `${(n / 1000 / 1000).toFixed(1)}M/s`;
  return `${(n / 1000 / 1000 / 1000).toFixed(1)}G/s`;
}

function api() {
  return window.__TAURI__;
}

function setFpsDisplay(on) {
  document.documentElement.dataset.fps = on ? "on" : "off";
}

function setMode(mode) {
  const value =
    mode === "collapsed-left" || mode === "collapsed-right" || mode === "collapsed"
      ? mode === "collapsed"
        ? "collapsed-right"
        : mode
      : "expanded";
  document.documentElement.dataset.mode = value;
}

async function boot() {
  while (!api()) {
    await new Promise((r) => setTimeout(r, 20));
  }

  const { invoke } = api().core;
  const { listen } = api().event;

  const root = document.documentElement;
  const percentEl = document.getElementById("percent");
  const ringEl = document.getElementById("ring");
  const barFillEl = document.getElementById("bar-fill");
  const upEls = [...document.querySelectorAll("[data-speed='up']")];
  const downEls = [...document.querySelectorAll("[data-speed='down']")];
  const fpsEl = document.getElementById("fps-value");
  const tempRingEl = document.getElementById("temp-ring");
  const tempEl = document.getElementById("temp");

  ringEl.style.strokeDasharray = `${RING_C}`;
  tempRingEl.style.strokeDasharray = `${RING_C}`;

  const last = {
    accent: "",
    memBand: "",
    memText: "",
    memOffset: "",
    barHeight: "",
    up: "",
    down: "",
    fpsText: "",
    fpsColor: "",
    tempText: "",
    tempColor: "",
    tempFont: "",
    tempOffset: "",
  };

  function renderFps(fps) {
    let text = "--";
    let color = "#a8a29e";
    if (fps != null && Number.isFinite(Number(fps))) {
      const shown = Math.round(Math.max(0, Number(fps)));
      text = `${shown}`;
      color = colorForFps(shown);
    }
    if (color !== last.fpsColor) {
      root.style.setProperty("--fps", color);
      last.fpsColor = color;
    }
    if (text !== last.fpsText) {
      fpsEl.textContent = text;
      last.fpsText = text;
    }
  }

  function renderTemp(celsius) {
    let text = "--";
    let color = "#a8a29e";
    let font = "";
    let offset = `${RING_C}`;
    if (celsius != null && Number.isFinite(Number(celsius))) {
      const value = Number(celsius);
      const shown = Math.round(value);
      text = `${shown}℃`;
      color = colorForTemp(shown);
      font = Math.abs(shown) >= 100 ? "12px" : "";
      const ratio = Math.max(0, Math.min(100, value)) / 100;
      offset = `${RING_C * (1 - ratio)}`;
    }
    if (color !== last.tempColor) {
      root.style.setProperty("--temp", color);
      last.tempColor = color;
    }
    if (font !== last.tempFont) {
      tempEl.style.fontSize = font;
      last.tempFont = font;
    }
    if (text !== last.tempText) {
      tempEl.textContent = text;
      last.tempText = text;
    }
    if (offset !== last.tempOffset) {
      tempRingEl.style.strokeDashoffset = offset;
      last.tempOffset = offset;
    }
  }

  function render(stats) {
    if (!stats) return;
    const percent = Math.max(0, Math.min(100, stats.memPercent ?? 0));
    const color = colorFor(percent);
    const memBand = percent < 50 ? "low" : "high";
    const memText = `${Math.round(percent)}%`;
    const memOffset = `${RING_C * (1 - percent / 100)}`;
    const barHeight = `${percent}%`;

    if (color !== last.accent) {
      root.style.setProperty("--accent", color);
      last.accent = color;
    }
    if (memBand !== last.memBand) {
      root.dataset.mem = memBand;
      last.memBand = memBand;
    }
    if (memText !== last.memText) {
      percentEl.textContent = memText;
      last.memText = memText;
    }
    if (memOffset !== last.memOffset) {
      ringEl.style.strokeDashoffset = memOffset;
      last.memOffset = memOffset;
    }
    if (barHeight !== last.barHeight) {
      barFillEl.style.height = barHeight;
      last.barHeight = barHeight;
    }

    if (stats.partial) {
      return;
    }

    const up = formatSpeed(stats.upBps);
    if (up !== last.up) {
      for (const el of upEls) el.textContent = up;
      last.up = up;
    }
    const down = formatSpeed(stats.downBps);
    if (down !== last.down) {
      for (const el of downEls) el.textContent = down;
      last.down = down;
    }
    renderFps(stats.fps);
    renderTemp(stats.cpuC);
  }

  await listen("mode", (event) => setMode(event.payload));
  await listen("fps-display", (event) => setFpsDisplay(Boolean(event.payload)));
  await listen("stats", (event) => render(event.payload));

  try {
    setMode(await invoke("get_mode"));
    const settings = await invoke("get_settings");
    setFpsDisplay(settings.showFps !== false);
    render(await invoke("get_stats"));
  } catch (err) {
    console.error(err);
  }

  const widget = document.getElementById("widget");
  widget.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    invoke("begin_drag");
  });

  document.addEventListener("mouseenter", () => invoke("set_hover", { hover: true }));
  document.addEventListener("mouseleave", () => invoke("set_hover", { hover: false }));

  document.addEventListener("contextmenu", (event) => {
    event.preventDefault();
    invoke("open_ball_menu").catch((err) => console.error(err));
  });
}

boot();
