const tabs = Array.from(document.querySelectorAll('[role="tab"]'));
const panels = new Map(
  Array.from(document.querySelectorAll('[role="tabpanel"]')).map((panel) => [panel.id, panel]),
);
const languageButtons = Array.from(document.querySelectorAll("[data-lang]"));
const downloadCards = Array.from(document.querySelectorAll("[data-download-target]"));
const downloadStatus = document.querySelector("[data-download-status]");
const downloadMessage = document.querySelector("[data-download-message]");
const releaseBadge = document.querySelector("[data-release-badge]");
const themeToggle = document.querySelector("[data-theme-toggle]");
const prismModeLabel = document.querySelector("[data-prism-mode]");
const desktopDownloads = readDesktopDownloads();

const translations = {
  en: {
    heroEyebrow: "Rust Multi-Protocol Proxy · Coding Agent Ready",
    heroSubline: "Refract live traffic into programmable insight.",
    heroText:
      "A one-stop proxy workbench for the AI era. Capture real traffic, rewrite and replay requests across HTTP/1–3 and QUIC, then hand verified evidence to your Coding Agent.",
    primaryCta: "Install",
    secondaryCta: "Read Docs",
    copyBtn: "Copy",
    copiedBtn: "Copied",
    metricProtocols: "Ingress Protocols",
    metricScripts: "True SSE & Sandbox",
    metricEvidence: "Evidence Drift",
    terminalReady: "Admin UI ready at http://127.0.0.1:9900/_bifrost/",
    terminalOk: "24 matching requests · HTTP/3 & TLS decoded · replay & curl export ready",
    terminalPort: "Isolated port :18888 active · Default rule inherited · main rules untouched",
    aiStepOneTitle: "Install the skill",
    aiStepTwoTitle: "Wait & capture real traffic",
    aiCaseLabel: "Agent case",
    aiCaseText:
      "“Capture the login flow, inspect headers, cookies, and JSON response shapes, then package a reusable Coding Agent skill for refreshing sessions.”",
    aiResult: "Verified traffic evidence becomes rules, replay scripts, docs, and a working skill.",
    appsTitle: "Download desktop apps",
    appsSubtitle: "Current release, direct download.",
    appsLoading: "Preparing current release links...",
    appsReady: "Ready. Click an app to download the current package.",
    appsError: "Download links are not available in this build.",
    macArmTitle: "macOS Apple Silicon",
    macArmText: "M1 / M2 / M3 / M4",
    macIntelTitle: "macOS Intel",
    macIntelText: "Intel Mac",
    windowsTitle: "Windows",
    windowsText: "x64 installer",
    windowsArmTitle: "Windows ARM64",
    windowsArmText: "ARM installer",
    stackEyebrow: "3D Architecture Stack",
    stackTitle: "Four precision layers from raw wire bytes to agent skills.",
    stackLead:
      "Hover or select any layer to inspect how Bifrost ingests, rewrites, captures, and shares traffic across devices and agents.",
    layerOneShort: "Multi-Protocol Ingress & Policy",
    layerTwoShort: "Rule Engine & QuickJS Sandbox",
    layerThreeShort: "Capture, Breakpoint & Replay",
    layerFourShort: "Agent Skills & Remote Mesh",
    layerOneTitle: "Multi-Protocol Ingress & Policy Center",
    layerOneText:
      "Listen on HTTP, SOCKS5, HTTPS, Shadowsocks 2022, Trojan, Hysteria 2, TUIC v5, and WireGuard with per-device routing, dynamic subscriptions, and local QUIC diagnostics.",
    layerOneLink: "Explore protocols & Policy Center →",
    layerTwoTitle: "Rule Engine & True-Streaming QuickJS",
    layerTwoText:
      "Combine exact/wildcard/regex matchers, global Default rules, verifiable share links, and per-stream QuickJS scripts for real-time SSE transforms and binary protocol parsing.",
    layerTwoLink: "Explore rule engine & scripts →",
    layerThreeTitle: "Observability, Breakpoint & Replay",
    layerThreeText:
      "Pause and edit live HTTP requests/responses with Breakpoint, query JSONPath fields across captured bodies, run Super Performance Mode, and replay requests with patches.",
    layerThreeLink: "Explore Breakpoint & Replay →",
    layerFourTitle: "Coding Agents, Client Admin & Remote",
    layerFourText:
      "Ship standard Agent Skills, isolate parallel tasks on temporary ports, administer remote Bifrost instances over HTTPS Admin API, or connect Feishu & Weixin IM channels.",
    layerFourLink: "Explore Agent Skills & Remote →",
    installEyebrow: "Install",
    installTitle: "Choose CLI precision or desktop comfort.",
    cliInstallLabel: "Terminal workflow",
    cliInstallTitle: "Install the CLI",
    cliInstallText: "Best for scripts, CI, terminals, and Coding Agents that need reproducible traffic evidence.",
    cliInstallLink: "CLI install guide →",
    desktopInstallLabel: "Visual workflow",
    desktopInstallTitle: "Install the desktop app",
    desktopInstallText: "Download the macOS DMG or Windows MSI, launch Bifrost, then inspect traffic and update from the app.",
    desktopInstallLink: "Desktop install guide →",
    workflowEyebrow: "Workflow",
    workflowTitle: "One proxy layer between real traffic and useful AI work.",
    workflowOneTitle: "Give agents real context",
    workflowOneText: "Capture headers, bodies, cookies, streams, and replay material instead of describing APIs by memory.",
    workflowTwoTitle: "Turn traffic into skills",
    workflowTwoText: "Let a Coding Agent read traffic evidence, infer flows, and package the result as a reusable skill.",
    workflowThreeTitle: "Replay before changing code",
    workflowThreeText: "Convert captured requests into reproducible curl, HAR, and replay runs before the agent edits anything.",
    workflowFourTitle: "Debug the edge cases",
    workflowFourText: "Combine rules, scripts, values, Breakpoint, and TLS controls when production-like behavior needs exact simulation.",
    startEyebrow: "Start",
    startTitle: "From zero to inspected traffic in four steps.",
    stepOne: "Install CLI or Desktop",
    stepTwo: "Start the daemon",
    stepThree: "Add a rule for one target",
    stepFour: "Replay and compare",
    footerNote: "Open-source Rust proxy workbench",
    footerDocsZh: "中文文档",
    footerDocsEn: "English Docs",
    footerDesktop: "Desktop",
  },
  zh: {
    heroEyebrow: "Rust 多协议代理内核 · 原生适配 Coding Agent",
    heroSubline: "把真实网络流量，折射成可编程的工程证据。",
    heroText:
      "Bifrost 是面向 AI 时代的一站式代理工作台。支持 HTTP/1–3 与 QUIC 多协议抓包、规则改写、断点调试与重放，并把可复现证据直接交给 Coding Agent。",
    primaryCta: "开始安装",
    secondaryCta: "阅读文档",
    copyBtn: "复制",
    copiedBtn: "已复制",
    metricProtocols: "种入站代理协议",
    metricScripts: "真流式 SSE 与沙箱",
    metricEvidence: "零偏差流量证据",
    terminalReady: "管理端已就绪：http://127.0.0.1:9900/_bifrost/",
    terminalOk: "24 条匹配请求 · 已解码 HTTP/3 与 TLS · 支持重放与 curl 导出",
    terminalPort: "临时隔离端口 :18888 已激活 · 自动继承 Default · 不污染主规则",
    aiStepOneTitle: "安装 Agent Skill",
    aiStepTwoTitle: "等待并捕获真实流量",
    aiCaseLabel: "Agent 协作示例",
    aiCaseText:
      "“抓取登录接口，核对请求头、Cookie 和 JSON 响应结构，再沉淀为一个可复用的 Coding Agent 会话刷新技能。”",
    aiResult: "真实流量证据直接转化为规则、回放脚本、文档与可运行技能。",
    appsTitle: "下载桌面端 App",
    appsSubtitle: "按当前发布版本生成直链，点击直接下载。",
    appsLoading: "正在准备当前版本下载链接...",
    appsReady: "已就绪，点击应用卡片即可下载当前安装包。",
    appsError: "当前构建未包含下载链接。",
    macArmTitle: "macOS Apple Silicon",
    macArmText: "M1 / M2 / M3 / M4",
    macIntelTitle: "macOS Intel",
    macIntelText: "Intel Mac",
    windowsTitle: "Windows",
    windowsText: "x64 安装包",
    windowsArmTitle: "Windows ARM64",
    windowsArmText: "ARM 安装包",
    stackEyebrow: "3D 架构分层",
    stackTitle: "四层精密流水线，从原始流量直达 Agent 技能。",
    stackLead: "悬停或点击任意层级，在三维视角中展开 Bifrost 的多协议入站、规则引擎、断点观测与远程协作能力。",
    layerOneShort: "多协议入站与策略中心",
    layerTwoShort: "规则引擎与 QuickJS 沙箱",
    layerThreeShort: "观测、断点与重放",
    layerFourShort: "Agent 技能与远程网络",
    layerOneTitle: "多协议入站与策略中心",
    layerOneText:
      "支持 HTTP、SOCKS5、HTTPS、Shadowsocks 2022、Trojan、Hysteria 2、TUIC v5 与 WireGuard 监听，按设备账号分流并提供本机 QUIC 诊断。",
    layerOneLink: "查看代理协议与策略中心 →",
    layerTwoTitle: "规则引擎与真流式 QuickJS",
    layerTwoText:
      "融合精确/通配/正则匹配、全局 Default 规则、可校验分享链接，以及按流隔离的 QuickJS 实时 SSE 转换与二进制协议解析。",
    layerTwoLink: "查看规则引擎与脚本 →",
    layerThreeTitle: "实时观测、Breakpoint 与重放",
    layerThreeText:
      "通过 Breakpoint 实时暂停改包、用 JSONPath 精准检索正文、开启超级性能模式并支持带 JSON Patch 的请求重放对比。",
    layerThreeLink: "查看 Breakpoint 与重放 →",
    layerFourTitle: "Coding Agent、Client 与远程协作",
    layerFourText:
      "一键安装标准 Agent Skills、通过临时端口隔离多任务、经独立 HTTPS 管理端口远程运维，并接入飞书/微信 IM Gateway。",
    layerFourLink: "查看 Agent Skill 与远程管理 →",
    installEyebrow: "安装",
    installTitle: "选择 CLI 的精确控制，或桌面端的顺手体验。",
    cliInstallLabel: "终端工作流",
    cliInstallTitle: "安装 CLI",
    cliInstallText: "适合脚本、CI、终端和需要真实流量证据的 Coding Agent。",
    cliInstallLink: "CLI 安装教程 →",
    desktopInstallLabel: "可视化工作流",
    desktopInstallTitle: "安装桌面端 App",
    desktopInstallText: "下载 macOS DMG 或 Windows MSI，启动后直接查看流量、编辑规则并完成更新。",
    desktopInstallLink: "桌面端安装教程 →",
    workflowEyebrow: "工作流",
    workflowTitle: "把真实流量和有用的 AI 工作接到一起。",
    workflowOneTitle: "给 Agent 真实上下文",
    workflowOneText: "抓取 headers、body、cookie、流式消息和可回放材料，不再靠记忆描述接口。",
    workflowTwoTitle: "把流量沉淀为技能",
    workflowTwoText: "让 Coding Agent 读取真实证据、理解业务流程，并包装成可复用的技能。",
    workflowThreeTitle: "改代码前先回放",
    workflowThreeText: "把抓到的请求转成可重复执行的 curl、HAR 和 replay run，再让 Agent 迭代。",
    workflowFourTitle: "调试复杂边界",
    workflowFourText: "用规则、脚本、Values、Breakpoint 和 TLS 控制组合出更接近真实生产行为的场景。",
    startEyebrow: "快速上手",
    startTitle: "四步从零开始看到真实流量。",
    stepOne: "安装 CLI 或桌面端",
    stepTwo: "后台启动服务",
    stepThree: "为目标添加一条规则",
    stepFour: "回放并对比结果",
    footerNote: "开源 Rust 代理工作台",
    footerDocsZh: "中文文档",
    footerDocsEn: "English Docs",
    footerDesktop: "桌面端",
  },
};

let currentLanguage = "en";
let prismAccent = "teal";
let prismPulse = 0;

function readDesktopDownloads() {
  const script = document.getElementById("desktop-downloads-data");
  if (!script?.textContent) return null;
  try {
    const data = JSON.parse(script.textContent);
    return data?.baseUrl && data?.assets ? data : null;
  } catch {
    return null;
  }
}

function assetUrl(target) {
  const asset = desktopDownloads?.assets?.[target];
  return asset ? new URL(asset, desktopDownloads.baseUrl).href : null;
}

function setTheme(theme) {
  const resolved = theme === "light" ? "light" : "dark";
  document.documentElement.dataset.theme = resolved;
  try {
    localStorage.setItem("bifrost-home-theme", resolved);
  } catch {
    // ignore storage restrictions
  }
}

function initTheme() {
  let saved = null;
  try {
    saved = localStorage.getItem("bifrost-home-theme");
  } catch {
    saved = null;
  }
  if (saved === "light" || saved === "dark") {
    setTheme(saved);
  } else {
    setTheme("dark");
  }
  themeToggle?.addEventListener("click", () => {
    const next = document.documentElement.dataset.theme === "light" ? "dark" : "light";
    setTheme(next);
    prismPulse = 1;
  });
}

function setDownloadMessage(key) {
  if (!downloadMessage) return;
  const dict = translations[currentLanguage] ?? translations.en;
  downloadMessage.textContent = dict[key] ?? translations.en[key] ?? "";
}

function setLanguage(language) {
  currentLanguage = translations[language] ? language : "en";
  const dict = translations[currentLanguage] ?? translations.en;
  document.documentElement.lang = currentLanguage === "zh" ? "zh-CN" : "en";
  for (const node of document.querySelectorAll("[data-i18n]")) {
    const value = dict[node.dataset.i18n];
    if (value) node.textContent = value;
  }
  const brandHref = document.querySelector(".brand")?.getAttribute("href") || "/";
  const basePrefix = brandHref.endsWith("/") ? brandHref : `${brandHref}/`;
  for (const link of document.querySelectorAll("[data-locale-href], [data-locale-href-zh]")) {
    if (link.dataset.localeHrefZh && link.dataset.localeHrefEn) {
      const rel = currentLanguage === "en" ? link.dataset.localeHrefEn : link.dataset.localeHrefZh;
      link.setAttribute("href", `${basePrefix}${rel}`);
    } else if (link.dataset.localeHref) {
      const prefix = currentLanguage === "en" ? "en/" : "";
      link.setAttribute("href", `${basePrefix}${prefix}${link.dataset.localeHref}`);
    }
  }
  for (const button of languageButtons) {
    button.setAttribute("aria-pressed", String(button.dataset.lang === currentLanguage));
  }
  applyDownloads();
}

function applyDownloads() {
  if (releaseBadge && desktopDownloads?.tag) {
    releaseBadge.textContent = `${desktopDownloads.tag} · Rust`;
  }
  if (downloadCards.length === 0) return;
  let readyCount = 0;
  for (const card of downloadCards) {
    const href = assetUrl(card.dataset.downloadTarget);
    if (!href) {
      card.href = "#";
      card.setAttribute("aria-disabled", "true");
      continue;
    }
    card.href = href;
    card.setAttribute("download", "");
    card.removeAttribute("aria-disabled");
    readyCount += 1;
  }
  if (downloadStatus) {
    downloadStatus.dataset.downloadStatus = readyCount > 0 ? "ready" : "error";
  }
  setDownloadMessage(readyCount > 0 ? "appsReady" : "appsError");
}

function activateTab(tab) {
  for (const current of tabs) {
    const selected = current === tab;
    current.setAttribute("aria-selected", String(selected));
    const panel = panels.get(current.getAttribute("aria-controls"));
    if (panel) {
      panel.hidden = !selected;
      panel.classList.toggle("is-active", selected);
    }
  }
  prismAccent = tab.dataset.accent || "teal";
  prismPulse = 1;
  if (prismModeLabel) {
    const labels = {
      teal: "CLI STREAM",
      blue: "DESKTOP CORE",
      amber: "AGENT EVIDENCE",
      spectrum: "RULE SPECTRUM",
    };
    prismModeLabel.textContent = labels[prismAccent] || "SPECTRUM LIVE";
  }
}

for (const tab of tabs) {
  tab.addEventListener("click", () => activateTab(tab));
  tab.addEventListener("keydown", (event) => {
    const index = tabs.indexOf(tab);
    const nextIndex =
      event.key === "ArrowRight"
        ? (index + 1) % tabs.length
        : event.key === "ArrowLeft"
          ? (index - 1 + tabs.length) % tabs.length
          : -1;
    if (nextIndex >= 0) {
      event.preventDefault();
      tabs[nextIndex].focus();
      activateTab(tabs[nextIndex]);
    }
  });
}

for (const card of downloadCards) {
  card.addEventListener("click", (event) => {
    if (card.getAttribute("aria-disabled") === "true") event.preventDefault();
  });
}

for (const button of languageButtons) {
  button.addEventListener("click", () => setLanguage(button.dataset.lang));
}

for (const button of document.querySelectorAll("[data-copy]")) {
  button.addEventListener("click", async () => {
    const text = button.dataset.copy;
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      // fallback ignored
    }
    const dict = translations[currentLanguage] ?? translations.en;
    button.textContent = dict.copiedBtn;
    button.classList.add("is-copied");
    setTimeout(() => {
      button.textContent = (translations[currentLanguage] ?? translations.en).copyBtn;
      button.classList.remove("is-copied");
    }, 1500);
  });
}

function initStack3D() {
  const scene = document.querySelector(".iso-scene");
  const slabs = Array.from(document.querySelectorAll("[data-layer-slab]"));
  const triggers = Array.from(document.querySelectorAll("[data-layer-trigger]"));
  if (!scene || slabs.length === 0) return;

  function selectLayer(index) {
    const key = String(index);
    scene.dataset.activeLayer = key;
    for (const slab of slabs) {
      slab.classList.toggle("is-selected", slab.dataset.layerSlab === key);
    }
    for (const trigger of triggers) {
      trigger.classList.toggle("is-selected", trigger.dataset.layerTrigger === key);
    }
  }

  for (const trigger of triggers) {
    const idx = trigger.dataset.layerTrigger;
    trigger.addEventListener("mouseenter", () => selectLayer(idx));
    trigger.addEventListener("focus", () => selectLayer(idx));
    trigger.addEventListener("click", () => selectLayer(idx));
  }
  for (const slab of slabs) {
    slab.addEventListener("click", () => selectLayer(slab.dataset.layerSlab));
  }
}

function initTiltAndSpotlights() {
  if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  const tiltShell = document.querySelector("[data-tilt-card]");
  const workbench = tiltShell?.querySelector(".workbench");
  if (tiltShell && workbench) {
    tiltShell.addEventListener("pointermove", (event) => {
      const rect = workbench.getBoundingClientRect();
      const px = (event.clientX - rect.left) / rect.width;
      const py = (event.clientY - rect.top) / rect.height;
      workbench.style.setProperty("--rx", `${((0.5 - py) * 7).toFixed(2)}deg`);
      workbench.style.setProperty("--ry", `${((px - 0.5) * 9).toFixed(2)}deg`);
      workbench.style.setProperty("--mx", `${(px * 100).toFixed(1)}%`);
      workbench.style.setProperty("--my", `${(py * 100).toFixed(1)}%`);
    });
    tiltShell.addEventListener("pointerleave", () => {
      workbench.style.setProperty("--rx", "0deg");
      workbench.style.setProperty("--ry", "0deg");
    });
  }

  for (const card of document.querySelectorAll("[data-spotlight]")) {
    card.addEventListener("pointermove", (event) => {
      const rect = card.getBoundingClientRect();
      card.style.setProperty("--sx", `${event.clientX - rect.left}px`);
      card.style.setProperty("--sy", `${event.clientY - rect.top}px`);
    });
  }
}

function initPrismScene() {
  const canvas = document.getElementById("bifrost-3d-canvas");
  if (!canvas) return;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;

  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  let width = 0;
  let height = 0;
  let dpr = 1;
  let targetYaw = 0;
  let targetPitch = 0;
  let camYaw = 0;
  let camPitch = 0;
  let active = true;

  const phi = (1 + Math.sqrt(5)) / 2;
  const rawIco = [
    [-1, phi, 0], [1, phi, 0], [-1, -phi, 0], [1, -phi, 0],
    [0, -1, phi], [0, 1, phi], [0, -1, -phi], [0, 1, -phi],
    [phi, 0, -1], [phi, 0, 1], [-phi, 0, -1], [-phi, 0, 1],
  ].map(([x, y, z]) => {
    const len = Math.hypot(x, y, z);
    return [x / len, y / len, z / len];
  });

  const icoEdges = [];
  for (let i = 0; i < rawIco.length; i += 1) {
    for (let j = i + 1; j < rawIco.length; j += 1) {
      const d = Math.hypot(
        rawIco[i][0] - rawIco[j][0],
        rawIco[i][1] - rawIco[j][1],
        rawIco[i][2] - rawIco[j][2],
      );
      if (d < 1.15) icoEdges.push([i, j]);
    }
  }

  const innerOct = [
    [0, 1, 0], [0, -1, 0], [1, 0, 0], [-1, 0, 0], [0, 0, 1], [0, 0, -1],
  ];
  const octEdges = [
    [0, 2], [0, 3], [0, 4], [0, 5],
    [1, 2], [1, 3], [1, 4], [1, 5],
    [2, 4], [4, 3], [3, 5], [5, 2],
  ];

  const satellites = [
    { label: ":9900", r: 1.72, speed: 0.38, tilt: 0.55, phase: 0.2, hue: "teal" },
    { label: "HTTP/3", r: 2.02, speed: -0.29, tilt: -0.62, phase: 1.9, hue: "blue" },
    { label: "TLS MITM", r: 1.88, speed: 0.31, tilt: 1.1, phase: 3.4, hue: "teal" },
    { label: "QUIC · HY2", r: 2.15, speed: -0.25, tilt: 0.32, phase: 4.7, hue: "blue" },
    { label: "QuickJS", r: 1.66, speed: 0.44, tilt: -0.95, phase: 5.5, hue: "amber" },
    { label: "AGENT", r: 2.08, speed: 0.26, tilt: 0.85, phase: 2.8, hue: "amber" },
  ];

  const packets = Array.from({ length: 24 }, (_, idx) => ({
    lane: idx % 3,
    t: (idx / 24) % 1,
    speed: 0.14 + (idx % 5) * 0.025,
  }));

  function resize() {
    const rect = canvas.getBoundingClientRect();
    width = Math.max(1, rect.width);
    height = Math.max(1, rect.height);
    dpr = Math.min(window.devicePixelRatio || 1, 2);
    canvas.width = Math.round(width * dpr);
    canvas.height = Math.round(height * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  }

  function rotate3D(x, y, z, rx, ry) {
    const cy = Math.cos(ry);
    const sy = Math.sin(ry);
    const x1 = x * cy - z * sy;
    const z1 = x * sy + z * cy;
    const cx = Math.cos(rx);
    const sx = Math.sin(rx);
    const y2 = y * cx - z1 * sx;
    const z2 = y * sx + z1 * cx;
    return [x1, y2, z2];
  }

  function project(x, y, z, cx, cy, scale) {
    const fov = 5.4;
    const depth = fov / Math.max(1.2, fov - z);
    return {
      x: cx + x * scale * depth,
      y: cy + y * scale * depth,
      depth,
      z,
    };
  }

  function palette() {
    const isLight = document.documentElement.dataset.theme === "light";
    return isLight
      ? {
          teal: "rgba(19, 165, 143,",
          blue: "rgba(53, 120, 229,",
          amber: "rgba(213, 121, 38,",
          wire: "rgba(17, 24, 22,",
          label: "#111816",
          glowAlpha: 0.22,
        }
      : {
          teal: "rgba(46, 230, 200,",
          blue: "rgba(94, 162, 255,",
          amber: "rgba(243, 161, 84,",
          wire: "rgba(220, 245, 238,",
          label: "#dff7f1",
          glowAlpha: 0.34,
        };
  }

  function renderFrame(timeMs) {
    const t = timeMs * 0.001;
    camYaw += (targetYaw - camYaw) * 0.06;
    camPitch += (targetPitch - camPitch) * 0.06;
    prismPulse *= 0.94;

    ctx.clearRect(0, 0, width, height);
    const pal = palette();
    const cx = width > 980 ? width * 0.64 : width * 0.52;
    const cy = width > 980 ? height * 0.48 : height * 0.34;
    const scale = Math.min(width, height) * (width > 980 ? 0.21 : 0.19);
    const baseRx = 0.28 + camPitch * 0.35 + Math.sin(t * 0.45) * 0.08;
    const baseRy = t * 0.34 + camYaw * 0.55;

    // Ambient spectral halo behind prism
    const accentColor =
      prismAccent === "blue" ? pal.blue : prismAccent === "amber" ? pal.amber : pal.teal;
    const halo = ctx.createRadialGradient(cx, cy, scale * 0.1, cx, cy, scale * 2.5);
    halo.addColorStop(0, `${accentColor}${pal.glowAlpha + prismPulse * 0.18})`);
    halo.addColorStop(0.55, `${pal.blue}${pal.glowAlpha * 0.35})`);
    halo.addColorStop(1, "rgba(0,0,0,0)");
    ctx.fillStyle = halo;
    ctx.fillRect(0, 0, width, height);

    // Tilted 3D perspective floor grid
    ctx.lineWidth = 1;
    ctx.strokeStyle = `${pal.teal}0.11)`;
    const gridY = 1.9;
    for (let g = -5; g <= 5; g += 1) {
      const a = project(...rotate3D(g * 0.72, gridY, -3.2, 0.26 + camPitch * 0.15, camYaw * 0.2), cx, cy, scale);
      const b = project(...rotate3D(g * 0.72, gridY, 2.2, 0.26 + camPitch * 0.15, camYaw * 0.2), cx, cy, scale);
      ctx.beginPath();
      ctx.moveTo(a.x, a.y);
      ctx.lineTo(b.x, b.y);
      ctx.stroke();
    }
    for (let gz = -4; gz <= 3; gz += 1) {
      const a = project(...rotate3D(-3.6, gridY, gz * 0.72, 0.26 + camPitch * 0.15, camYaw * 0.2), cx, cy, scale);
      const b = project(...rotate3D(3.6, gridY, gz * 0.72, 0.26 + camPitch * 0.15, camYaw * 0.2), cx, cy, scale);
      ctx.beginPath();
      ctx.moveTo(a.x, a.y);
      ctx.lineTo(b.x, b.y);
      ctx.stroke();
    }

    // 3D Gyroscope orbital rings
    const drawRing = (radius, tiltX, tiltZ, spin, colorStr, dash) => {
      ctx.save();
      if (dash) ctx.setLineDash([4, 6]);
      ctx.beginPath();
      const segs = 64;
      for (let s = 0; s <= segs; s += 1) {
        const a = (s / segs) * Math.PI * 2 + spin;
        let x = Math.cos(a) * radius;
        let y = Math.sin(a) * radius * Math.cos(tiltX);
        let z = Math.sin(a) * radius * Math.sin(tiltX);
        const cz = Math.cos(tiltZ);
        const sz = Math.sin(tiltZ);
        const rx = x * cz - y * sz;
        const ry = x * sz + y * cz;
        const p = project(...rotate3D(rx, ry, z, baseRx * 0.6, camYaw * 0.35), cx, cy, scale);
        if (s === 0) ctx.moveTo(p.x, p.y);
        else ctx.lineTo(p.x, p.y);
      }
      ctx.strokeStyle = colorStr;
      ctx.lineWidth = 1.2;
      ctx.stroke();
      ctx.restore();
    };

    drawRing(1.75, 1.15, 0.35, t * 0.22, `${pal.teal}0.34)`, false);
    drawRing(2.12, -1.05, -0.42, -t * 0.16, `${pal.blue}0.28)`, true);

    // 3D Spectral refraction beams & live animated packets
    const lanes = [
      { yOut: -0.78, zOut: 0.45, color: pal.teal },
      { yOut: 0.04, zOut: -0.25, color: pal.blue },
      { yOut: 0.84, zOut: 0.35, color: pal.amber },
    ];

    for (let li = 0; li < lanes.length; li += 1) {
      const lane = lanes[li];
      const pIn = project(...rotate3D(-3.4, (li - 1) * 0.14, 0.1, baseRx * 0.4, camYaw * 0.25), cx, cy, scale);
      const pMid = project(0, 0, 0, cx, cy, scale);
      const pOut = project(...rotate3D(3.3, lane.yOut, lane.zOut, baseRx * 0.4, camYaw * 0.25), cx, cy, scale);

      ctx.beginPath();
      ctx.moveTo(pIn.x, pIn.y);
      ctx.quadraticCurveTo((pIn.x + pMid.x) * 0.5, pIn.y, pMid.x, pMid.y);
      ctx.strokeStyle = `${pal.wire}0.12)`;
      ctx.lineWidth = 1.2;
      ctx.stroke();

      ctx.beginPath();
      ctx.moveTo(pMid.x, pMid.y);
      ctx.quadraticCurveTo((pMid.x + pOut.x) * 0.5, pOut.y, pOut.x, pOut.y);
      ctx.strokeStyle = `${lane.color}0.32)`;
      ctx.lineWidth = 1.6;
      ctx.stroke();
    }

    for (const pkt of packets) {
      if (!reducedMotion) pkt.t = (pkt.t + pkt.speed * 0.016) % 1;
      const lane = lanes[pkt.lane];
      let x3, y3, z3;
      if (pkt.t < 0.46) {
        const u = pkt.t / 0.46;
        x3 = -3.4 * (1 - u);
        y3 = (pkt.lane - 1) * 0.14 * (1 - u);
        z3 = 0.1 * (1 - u);
      } else {
        const u = (pkt.t - 0.46) / 0.54;
        x3 = 3.3 * u;
        y3 = lane.yOut * Math.sin(u * Math.PI * 0.5);
        z3 = lane.zOut * u;
      }
      const pt = project(...rotate3D(x3, y3, z3, baseRx * 0.4, camYaw * 0.25), cx, cy, scale);
      const col = pkt.t < 0.46 ? pal.wire : lane.color;
      ctx.beginPath();
      ctx.arc(pt.x, pt.y, 2.4 * pt.depth, 0, Math.PI * 2);
      ctx.fillStyle = `${col}0.92)`;
      ctx.fill();
    }

    // Outer 3D Icosahedral Bifrost Prism
    const pulseScale = 1 + prismPulse * 0.09;
    const projIco = rawIco.map(([x, y, z]) =>
      project(...rotate3D(x * pulseScale, y * pulseScale, z * pulseScale, baseRx, baseRy), cx, cy, scale),
    );
    for (const [a, b] of icoEdges) {
      const pa = projIco[a];
      const pb = projIco[b];
      const avgDepth = (pa.depth + pb.depth) * 0.5;
      const alpha = Math.max(0.14, Math.min(0.85, (avgDepth - 0.72) * 1.45));
      ctx.beginPath();
      ctx.moveTo(pa.x, pa.y);
      ctx.lineTo(pb.x, pb.y);
      ctx.strokeStyle = `${accentColor}${alpha.toFixed(2)})`;
      ctx.lineWidth = avgDepth > 1 ? 1.55 : 0.9;
      ctx.stroke();
    }

    for (const v of projIco) {
      ctx.beginPath();
      ctx.arc(v.x, v.y, Math.max(1.5, 2.4 * v.depth), 0, Math.PI * 2);
      ctx.fillStyle = `${pal.teal}${Math.min(0.95, v.depth * 0.7).toFixed(2)})`;
      ctx.fill();
    }

    // Inner counter-rotating Octahedral Core
    const projOct = innerOct.map(([x, y, z]) =>
      project(...rotate3D(x * 0.54, y * 0.54, z * 0.54, -baseRx * 1.3, -baseRy * 1.45), cx, cy, scale),
    );
    for (const [a, b] of octEdges) {
      ctx.beginPath();
      ctx.moveTo(projOct[a].x, projOct[a].y);
      ctx.lineTo(projOct[b].x, projOct[b].y);
      ctx.strokeStyle = `${pal.amber}0.68)`;
      ctx.lineWidth = 1.25;
      ctx.stroke();
    }

    // Orbiting 3D Protocol Satellites
    const renderedSats = satellites.map((sat) => {
      const ang = sat.phase + t * sat.speed;
      const sx = Math.cos(ang) * sat.r;
      const sy = Math.sin(ang) * sat.r * Math.sin(sat.tilt) * 0.65;
      const sz = Math.sin(ang) * sat.r * Math.cos(sat.tilt);
      const p = project(...rotate3D(sx, sy, sz, baseRx * 0.45, camYaw * 0.3), cx, cy, scale);
      return { sat, p };
    });
    renderedSats.sort((a, b) => a.p.z - b.p.z);

    ctx.font = "600 11px ui-monospace, SFMono-Regular, Menlo, monospace";
    for (const { sat, p } of renderedSats) {
      const col = sat.hue === "blue" ? pal.blue : sat.hue === "amber" ? pal.amber : pal.teal;
      const alpha = Math.max(0.28, Math.min(0.95, (p.depth - 0.65) * 1.55));
      ctx.beginPath();
      ctx.arc(p.x, p.y, 4 * p.depth, 0, Math.PI * 2);
      ctx.fillStyle = `${col}${alpha.toFixed(2)})`;
      ctx.fill();
      ctx.beginPath();
      ctx.arc(p.x, p.y, 8 * p.depth, 0, Math.PI * 2);
      ctx.strokeStyle = `${col}${(alpha * 0.38).toFixed(2)})`;
      ctx.lineWidth = 1;
      ctx.stroke();
      ctx.globalAlpha = alpha * 0.85;
      ctx.fillStyle = pal.label;
      ctx.fillText(sat.label, p.x + 11, p.y + 4);
      ctx.globalAlpha = 1;
    }
  }

  function loop(now) {
    if (!active) return;
    renderFrame(now);
    if (!reducedMotion) requestAnimationFrame(loop);
  }

  resize();
  window.addEventListener("resize", resize);
  window.addEventListener("pointermove", (event) => {
    targetYaw = (event.clientX / Math.max(1, window.innerWidth) - 0.5) * 1.3;
    targetPitch = (event.clientY / Math.max(1, window.innerHeight) - 0.5) * 0.9;
  });
  document.addEventListener("visibilitychange", () => {
    active = !document.hidden;
    if (active && !reducedMotion) requestAnimationFrame(loop);
  });

  requestAnimationFrame(loop);
}

initTheme();
initStack3D();
initTiltAndSpotlights();
initPrismScene();

if (navigator.language?.toLowerCase().startsWith("zh")) {
  setLanguage("zh");
} else {
  setLanguage("en");
}
