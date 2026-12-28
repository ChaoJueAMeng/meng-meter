function api() {
  return window.__TAURI__;
}

function kindOf() {
  const query = new URLSearchParams(location.search).get("kind");
  if (query === "gpu" || query === "fps" || query === "cpu") return query;
  const data = document.documentElement.dataset.kind;
  if (data === "gpu" || data === "fps" || data === "cpu") return data;
  try {
    const label = String(api().window.getCurrentWindow().label || "");
    if (label.endsWith("-gpu")) return "gpu";
    if (label.endsWith("-fps")) return "fps";
    if (label.endsWith("-cpu")) return "cpu";
  } catch (err) {
    console.error(err);
  }
  return "cpu";
}

function caption(kind) {
  if (kind === "gpu") return "GPU";
  if (kind === "fps") return "FPS";
  return "CPU";
}

function locked() {
  return document.documentElement.dataset.locked !== "off";
}

function applyStyle(colorInput, opacityInput, color, opacity) {
  const root = document.documentElement.style;
  root.setProperty("--ink", color);
  root.setProperty("--fade", String(opacity));
  colorInput.value = color;
  opacityInput.value = String(Math.round(opacity * 100));
}

function applyBox(w, h) {
  const root = document.documentElement.style;
  if (Number.isFinite(Number(w))) {
    root.setProperty("--box-w", `${w}px`);
  }
  if (Number.isFinite(Number(h))) {
    root.setProperty("--box-h", `${h}px`);
  }
}

function setShown(eye, shown, animate) {
  const root = document.documentElement;
  root.dataset.shown = shown ? "on" : "off";
  const label = shown ? "隐藏组件" : "显示组件";
  eye.setAttribute("aria-label", label);
  eye.title = label;
  if (!animate) return;
  eye.classList.remove("blink");
  void eye.offsetWidth;
  eye.classList.add("blink");
}

function formatReadout(kind, stats) {
  if (kind === "fps") {
    const fps = stats.fps;
    if (fps == null || !Number.isFinite(Number(fps))) {
      return "--";
    }
    return String(Math.round(Math.max(0, Number(fps))));
  }
  const celsius = kind === "gpu" ? stats.gpuC : stats.cpuC;
  if (celsius == null || !Number.isFinite(Number(celsius))) {
    return "--";
  }
  return `${Math.round(Number(celsius))}℃`;
}

async function boot() {
  while (!api()) {
    await new Promise((r) => setTimeout(r, 20));
  }
  const kind = kindOf();
  document.documentElement.dataset.kind = kind;
  const { invoke } = api().core;
  const { listen } = api().event;
  const valueEl = document.getElementById("value");
  const colorInput = document.getElementById("color");
  const opacityInput = document.getElementById("opacity");
  const eye = document.getElementById("eye");
  document.getElementById("caption").textContent = caption(kind);

  function applyState(state) {
    if (!state) return;
    if (state.kind) {
      document.documentElement.dataset.kind = state.kind;
    }
    document.documentElement.dataset.locked = state.locked ? "on" : "off";
    setShown(eye, state.shown !== false, false);
    applyStyle(colorInput, opacityInput, state.color || "#ffffff", Number(state.opacity) || 0.92);
    applyBox(state.w, state.h);
  }

  await listen("overlay-lock", (event) => {
    document.documentElement.dataset.locked = event.payload ? "on" : "off";
  });
  await listen("overlay-shown", (event) => {
    if (event.payload?.kind !== kind) return;
    setShown(eye, Boolean(event.payload.shown), false);
  });
  await listen("overlay-sync", (event) => {
    if (event.payload?.kind && event.payload.kind !== kind) return;
    applyState(event.payload);
  });
  await listen("overlay-box", (event) => {
    applyBox(event.payload?.w, event.payload?.h);
  });

  try {
    applyState(await invoke("get_overlay", { kind }));
  } catch (err) {
    console.error(err);
  }

  let lastText = "";
  function paint(stats) {
    const next = formatReadout(kind, stats || {});
    if (next !== lastText) {
      valueEl.textContent = next;
      lastText = next;
    }
  }

  await listen("overlay-stats", (event) => paint(event.payload));
  try {
    paint(await invoke("get_overlay_stats"));
  } catch (err) {
    console.error(err);
  }

  const frame = document.getElementById("frame");
  frame.addEventListener("pointerdown", (event) => {
    if (event.button !== 0 || locked()) return;
    const handle = event.target.closest?.("[data-corner], [data-edge]");
    const corner = handle?.dataset.corner || handle?.dataset.edge;
    if (corner) {
      event.preventDefault();
      invoke("overlay_begin_resize", { kind, corner });
      return;
    }
    invoke("overlay_begin_drag", { kind });
  });

  let styleTimer = 0;
  function queueStyle() {
    const nextColor = colorInput.value;
    const nextOpacity = Number(opacityInput.value) / 100;
    applyStyle(colorInput, opacityInput, nextColor, nextOpacity);
    clearTimeout(styleTimer);
    styleTimer = setTimeout(() => {
      invoke("save_overlay_style", {
        kind,
        color: nextColor,
        opacity: nextOpacity,
      }).catch((err) => console.error(err));
    }, 80);
  }
  colorInput.addEventListener("input", queueStyle);
  opacityInput.addEventListener("input", queueStyle);

  eye.addEventListener("pointerdown", (event) => event.stopPropagation());
  eye.addEventListener("click", async () => {
    if (locked()) return;
    const next = document.documentElement.dataset.shown === "off";
    setShown(eye, next, true);
    try {
      await invoke("set_overlay_shown", { kind, shown: next });
    } catch (err) {
      console.error(err);
      setShown(eye, !next, false);
    }
  });
  document.addEventListener("contextmenu", (event) => event.preventDefault());
}

boot();
