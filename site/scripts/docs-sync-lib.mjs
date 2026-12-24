import fs from "node:fs";
import fsp from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

export const repoRoot = path.resolve(__dirname, "../..");
export const docsRoot = path.join(repoRoot, "docs");
export const docsEnRoot = path.join(repoRoot, "docs-en");
export const outputRoot = path.join(repoRoot, "site", "src", "content", "docs");

const knownPages = new Map(
  [
    [
      "docs/README.md",
      {
        target: "reference/index.md",
        section: "core",
        title: "文档总览",
        description: "Bifrost 文档目录与推荐阅读路径。",
        order: 1,
      },
    ],
    [
      "docs/overview.md",
      {
        target: "getting-started/overview.md",
        section: "getting-started",
        title: "项目概览",
        description: "用几分钟理解 Bifrost 的定位、能力边界和适合的使用场景。",
        order: 10,
      },
    ],
    [
      "docs/getting-started.md",
      {
        target: "getting-started/installation.md",
        section: "getting-started",
        title: "安装与启动",
        description: "安装与启动 Bifrost（CLI、桌面端与源码构建）、管理端入口与卸载方式。",
        order: 20,
      },
    ],
    [
      "docs/mobile-proxy.md",
      {
        target: "getting-started/mobile-proxy.md",
        section: "getting-started",
        title: "移动端连接 Bifrost",
        description: "让 iPhone、iPad 或 Android 设备连接到 PC、Mac 或 Linux 上运行的 Bifrost 代理。",
        order: 25,
      },
    ],
    [
      "docs/cli-quick-start.md",
      {
        target: "getting-started/cli-quick-start.md",
        section: "getting-started",
        title: "CLI 快速开始",
        description: "按场景快速掌握 Bifrost CLI 的常用工作流。",
        order: 30,
      },
    ],
    [
      "docs/desktop.md",
      {
        target: "getting-started/desktop.md",
        section: "getting-started",
        title: "桌面版安装与构建",
        description: "桌面版安装方式、本地构建步骤与常见注意事项。",
        order: 40,
      },
    ],
    [
      "docs/cli.md",
      {
        target: "reference/cli.md",
        section: "core",
        title: "CLI 详细命令",
        description: "Bifrost CLI 命令、参数与环境变量的完整参考。",
        order: 110,
      },
    ],
    [
      "docs/rules/proxy-setup.md",
      {
        section: "core",
        title: "代理协议、账号与证书",
        description: "针对 HTTP、SOCKS5、HTTPS、Shadowsocks、Trojan、Hysteria 2、TUIC v5 与 WireGuard 的配置、账号与证书管理。",
        order: 112,
      },
    ],
    [
      "docs/rules/policy-center.md",
      {
        section: "core",
        title: "策略中心",
        description: "设备账号下发、按协议/账号分流、sing-box 规则集订阅、版本回滚与 QUIC 协议诊断。",
        order: 114,
      },
    ],
    [
      "docs/client-admin.md",
      {
        target: "reference/client-admin.md",
        section: "core",
        title: "Client 远程管理",
        description: "通过 Admin API 直连并管理另一台 Bifrost 的目标配置、登录、安全边界与常用工作流。",
        order: 115,
      },
    ],
    [
      "docs/agent-manager.md",
      {
        target: "reference/agent-manager.md",
        section: "core",
        title: "IM Agent Manager",
        description: "Provider 级管家模式、隔离工作区、后台 Worker 调度、飞书富文本气泡与进度卡、Git Worktree 与跨设备派发指南。",
        order: 117,
      },
    ],
    [
      "docs/agent-skill.md",
      {
        target: "reference/agent-skill.md",
        section: "core",
        title: "Agent Skill 安装说明",
        description: "Bifrost Agent Skill 的安装方式、远程模式边界与使用入口。",
        order: 118,
      },
    ],
    [
      "docs/breakpoint.md",
      {
        target: "reference/breakpoint.md",
        section: "core",
        title: "Breakpoint 断点调试",
        description: "在转发 HTTP 流量时暂停、检查、编辑并恢复匹配的请求或响应。",
        order: 120,
      },
    ],
    [
      "docs/replay.md",
      {
        target: "reference/replay.md",
        section: "core",
        title: "请求重放说明",
        description: "请求重放能力、集合管理、支持类型与使用建议。",
        order: 125,
      },
    ],
    [
      "docs/scripts.md",
      {
        target: "reference/scripting.md",
        section: "core",
        title: "脚本开发与沙箱",
        description: "QuickJS 脚本管理、运行时对象、示例与沙箱配置说明。",
        order: 130,
      },
    ],
    [
      "docs/values.md",
      {
        target: "reference/values.md",
        section: "core",
        title: "Values 使用说明",
        description: "Values 存储、规则引用、CLI 管理与脚本访问说明。",
        order: 135,
      },
    ],
    [
      "docs/rule.md",
      {
        target: "reference/rule-engine.md",
        section: "rules",
        title: "规则引擎与语法",
        description: "Bifrost 规则系统的完整语法、默认规则、分享校验与自动 TLS 解包边界。",
        order: 200,
      },
    ],
    [
      "docs/operation.md",
      {
        target: "reference/operations.md",
        section: "rules",
        title: "操作符与模板变量",
        description: "规则操作符语法、Value 类型、模板变量、数据格式与完整协议索引。",
        order: 204,
      },
    ],
    [
      "docs/pattern.md",
      {
        target: "reference/patterns.md",
        section: "rules",
        title: "匹配模式",
        description: "域名、IP/CIDR、通配符、路径通配、正则与否定规则的完整匹配规范。",
        order: 202,
      },
    ],
    [
      "docs/rules/README.md",
      {
        target: "reference/rules/index.md",
        section: "rules",
        title: "规则协议手册",
        description: "按协议类别组织的 Bifrost Rules 语法与能力目录。",
        order: 206,
      },
    ],
    [
      "docs/rules/rule-priority.md",
      {
        section: "rules",
        title: "规则优先级",
        description: "规则优先级计算、冲突裁决与合并执行顺序。",
        order: 208,
      },
    ],
    [
      "docs/rules/routing.md",
      {
        section: "rules",
        title: "路由与转发",
        description: "独立开关、动态出口、DNS、主机转发、上游代理、HTTP/3、PAC 与隧道控制。",
        order: 210,
      },
    ],
    [
      "docs/rules/request-modification.md",
      {
        section: "rules",
        title: "请求改写",
        description: "请求头、Cookie、方法、认证、CORS 与编码等请求侧改写说明。",
        order: 220,
      },
    ],
    [
      "docs/rules/response-modification.md",
      {
        section: "rules",
        title: "响应改写",
        description: "响应头、Cookie、CORS、缓存、下载、Trailers 与内容类型改写说明。",
        order: 230,
      },
    ],
    [
      "docs/rules/url-manipulation.md",
      {
        section: "rules",
        title: "URL 改写",
        description: "URL 查询参数与路径替换的改写能力。",
        order: 240,
      },
    ],
    [
      "docs/rules/body-manipulation.md",
      {
        section: "rules",
        title: "Body 与内容注入",
        description: "文件/模板响应、请求与响应 Body 改写及 HTML/CSS/JS 注入能力。",
        order: 250,
      },
    ],
    [
      "docs/rules/timing-throttle.md",
      {
        section: "rules",
        title: "延迟与限速",
        description: "请求/响应延迟与上传/下载带宽限速模拟说明。",
        order: 270,
      },
    ],
    [
      "docs/rules/status-redirect.md",
      {
        section: "rules",
        title: "状态码与重定向",
        description: "合成状态码、响应状态码替换与 URL 重定向能力。",
        order: 260,
      },
    ],
    [
      "docs/rules/filters.md",
      {
        section: "rules",
        title: "过滤器与控制",
        description: "includeFilter、excludeFilter、passthrough、delete 与 skip 规则说明。",
        order: 280,
      },
    ],
    [
      "docs/rules/websocket.md",
      {
        section: "rules",
        title: "WebSocket 规则",
        description: "WebSocket 协议转发、路径拼接与隧道处理说明。",
        order: 300,
      },
    ],
    [
      "docs/rules/scripts.md",
      {
        section: "rules",
        title: "脚本规则",
        description: "在 Rules 中挂载 reqScript、resScript、resStreamScript、decode 与 bp 协议。",
        order: 290,
      },
    ],
    [
      "docs/rules/patterns.md",
      {
        section: "rules",
        title: "匹配模式速查与案例",
        description: "常见 URL 匹配模式真值表、边界案例与排障速查。",
        order: 310,
      },
    ],
    [
      "docs/architecture.md",
      {
        target: "reference/architecture.md",
        section: "engineering",
        title: "项目结构与模块说明",
        description: "Bifrost 代码仓库结构与核心 crate 模块说明。",
        order: 410,
      },
    ],
    [
      "docs/coverage.md",
      {
        target: "reference/coverage.md",
        section: "engineering",
        title: "测试覆盖率机制",
        description: "单元、集成与 E2E 合并覆盖率度量及 90% 棘轮门禁工作流。",
        order: 420,
      },
    ],
  ].map(([source, config]) => [normalizePath(source), config]),
);

const knownEnglishPages = new Map(
  [
    [
      "docs-en/README.md",
      {
        target: "en/reference/index.md",
        section: "core",
        title: "Documentation Overview",
        description: "Bifrost documentation directory and recommended reading paths.",
        order: 1,
      },
    ],
    [
      "docs-en/overview.md",
      {
        target: "en/getting-started/overview.md",
        section: "getting-started",
        title: "Project Overview",
        description: "Understand Bifrost positioning, scope, and common use cases.",
        order: 10,
      },
    ],
    [
      "docs-en/getting-started.md",
      {
        target: "en/getting-started/installation.md",
        section: "getting-started",
        title: "Installation and Startup",
        description: "Install and start Bifrost via CLI, desktop app, or source build, plus Admin UI and uninstall steps.",
        order: 20,
      },
    ],
    [
      "docs-en/mobile-proxy.md",
      {
        target: "en/getting-started/mobile-proxy.md",
        section: "getting-started",
        title: "Connect a Mobile Device to Bifrost",
        description: "Connect iPhone, iPad, and Android devices to Bifrost on a PC, Mac, or Linux host.",
        order: 25,
      },
    ],
    [
      "docs-en/cli-quick-start.md",
      {
        target: "en/getting-started/cli-quick-start.md",
        section: "getting-started",
        title: "CLI Quick Start",
        description: "Task-oriented Bifrost CLI workflows.",
        order: 30,
      },
    ],
    [
      "docs-en/desktop.md",
      {
        target: "en/getting-started/desktop.md",
        section: "getting-started",
        title: "Desktop Installation and Build",
        description: "Desktop app installation, local build steps, and notes.",
        order: 40,
      },
    ],
    [
      "docs-en/cli.md",
      {
        target: "en/reference/cli.md",
        section: "core",
        title: "CLI Command Reference",
        description: "Bifrost CLI commands, flags, environment variables, and workflows.",
        order: 110,
      },
    ],
    [
      "docs-en/rules/proxy-setup.md",
      {
        section: "core",
        title: "Proxy Protocols, Accounts & Certificates",
        description: "Configure HTTP, SOCKS5, HTTPS, Shadowsocks, Trojan, Hysteria 2, TUIC v5, and WireGuard listeners, credentials, and CAs.",
        order: 112,
      },
    ],
    [
      "docs-en/rules/policy-center.md",
      {
        section: "core",
        title: "Policy Center",
        description: "Issue device accounts, bind routes by protocol/account, serve sing-box rule sets, roll back revisions, and run QUIC diagnostics.",
        order: 114,
      },
    ],
    [
      "docs-en/client-admin.md",
      {
        target: "en/reference/client-admin.md",
        section: "core",
        title: "Client Remote Administration",
        description: "Configure targets, authenticate, and manage another Bifrost directly through its Admin API.",
        order: 115,
      },
    ],
    [
      "docs-en/agent-manager.md",
      {
        target: "en/reference/agent-manager.md",
        section: "core",
        title: "IM Agent Manager",
        description: "Per-provider Manager mode, isolated workspaces, background workers, Feishu post bubbles & progress cards, Git worktrees, and cross-device dispatch.",
        order: 117,
      },
    ],
    [
      "docs-en/agent-skill.md",
      {
        target: "en/reference/agent-skill.md",
        section: "core",
        title: "Agent Skill Installation",
        description: "Install and use the Bifrost Agent Skills and understand the two remote modes.",
        order: 118,
      },
    ],
    [
      "docs-en/breakpoint.md",
      {
        target: "en/reference/breakpoint.md",
        section: "core",
        title: "Breakpoint Debugging",
        description: "Pause, inspect, edit, and resume matched HTTP requests and responses.",
        order: 120,
      },
    ],
    [
      "docs-en/replay.md",
      {
        target: "en/reference/replay.md",
        section: "core",
        title: "Request Replay",
        description: "Request replay capabilities, collections, supported formats, and usage guidance.",
        order: 125,
      },
    ],
    [
      "docs-en/scripts.md",
      {
        target: "en/reference/scripting.md",
        section: "core",
        title: "Scripting & Sandbox",
        description: "QuickJS script management, runtime objects, recipes, and sandbox configuration.",
        order: 130,
      },
    ],
    [
      "docs-en/values.md",
      {
        target: "en/reference/values.md",
        section: "core",
        title: "Values Guide",
        description: "Values storage, rule references, CLI management, and script access.",
        order: 135,
      },
    ],
    [
      "docs-en/rule.md",
      {
        target: "en/reference/rule-engine.md",
        section: "rules",
        title: "Rule Engine & Syntax",
        description: "Bifrost rule syntax, global Default rule, share verification, and auto TLS interception boundaries.",
        order: 200,
      },
    ],
    [
      "docs-en/operation.md",
      {
        target: "en/reference/operations.md",
        section: "rules",
        title: "Operations & Templates",
        description: "Operation syntax, value types, template variables, data formats, and complete protocol index.",
        order: 204,
      },
    ],
    [
      "docs-en/pattern.md",
      {
        target: "en/reference/patterns.md",
        section: "rules",
        title: "Matching Patterns",
        description: "Complete specification for domain, IP/CIDR, wildcard, path wildcard, regex, and negated patterns.",
        order: 202,
      },
    ],
    [
      "docs-en/rules/README.md",
      {
        target: "en/reference/rules/index.md",
        section: "rules",
        title: "Rules Protocol Reference",
        description: "Bifrost Rules syntax and capability catalog organized by protocol category.",
        order: 206,
      },
    ],
    [
      "docs-en/rules/rule-priority.md",
      {
        section: "rules",
        title: "Rule Priority",
        description: "Rule priority scoring, conflict resolution, and merge execution order.",
        order: 208,
      },
    ],
    [
      "docs-en/rules/routing.md",
      {
        section: "rules",
        title: "Routing & Forwarding",
        description: "Standalone switches, dynamic egress, DNS, host forwarding, upstream proxies, HTTP/3, PAC, and tunnels.",
        order: 210,
      },
    ],
    [
      "docs-en/rules/request-modification.md",
      {
        section: "rules",
        title: "Request Modification",
        description: "Request headers, cookies, method, auth, CORS, and encoding rewrite operations.",
        order: 220,
      },
    ],
    [
      "docs-en/rules/response-modification.md",
      {
        section: "rules",
        title: "Response Modification",
        description: "Response headers, cookies, CORS, cache, downloads, trailers, and content-type rewrites.",
        order: 230,
      },
    ],
    [
      "docs-en/rules/url-manipulation.md",
      {
        section: "rules",
        title: "URL Manipulation",
        description: "URL query-parameter and path replacement capabilities.",
        order: 240,
      },
    ],
    [
      "docs-en/rules/body-manipulation.md",
      {
        section: "rules",
        title: "Body & Content Injection",
        description: "File/template mocks, request and response body manipulation, and HTML/CSS/JS injection.",
        order: 250,
      },
    ],
    [
      "docs-en/rules/timing-throttle.md",
      {
        section: "rules",
        title: "Delay & Throttling",
        description: "Request/response delays and upload/download throughput limiting.",
        order: 270,
      },
    ],
    [
      "docs-en/rules/status-redirect.md",
      {
        section: "rules",
        title: "Status & Redirect",
        description: "Synthetic status codes, status replacement, and URL redirects.",
        order: 260,
      },
    ],
    [
      "docs-en/rules/filters.md",
      {
        section: "rules",
        title: "Filters & Control",
        description: "includeFilter, excludeFilter, passthrough, delete, and skip rules.",
        order: 280,
      },
    ],
    [
      "docs-en/rules/websocket.md",
      {
        section: "rules",
        title: "WebSocket Rules",
        description: "WebSocket routing, path concatenation, and tunnel behavior.",
        order: 300,
      },
    ],
    [
      "docs-en/rules/scripts.md",
      {
        section: "rules",
        title: "Script Rules",
        description: "Attach reqScript, resScript, resStreamScript, decode, and bp protocols in rules.",
        order: 290,
      },
    ],
    [
      "docs-en/rules/patterns.md",
      {
        section: "rules",
        title: "Pattern Cookbook & Examples",
        description: "Practical URL matching truth tables, edge cases, and troubleshooting examples.",
        order: 310,
      },
    ],
    [
      "docs-en/architecture.md",
      {
        target: "en/reference/architecture.md",
        section: "engineering",
        title: "Project Structure & Modules",
        description: "Repository layout and core Rust crate descriptions.",
        order: 410,
      },
    ],
    [
      "docs-en/coverage.md",
      {
        target: "en/reference/coverage.md",
        section: "engineering",
        title: "Test Coverage Mechanism",
        description: "Merged unit, integration, and E2E coverage measurement and the 90% ratchet gate.",
        order: 420,
      },
    ],
  ].map(([source, config]) => [normalizePath(source), config]),
);

export function normalizePath(value) {
  return value.replaceAll(path.sep, "/");
}

function quoteYaml(value) {
  return JSON.stringify(value);
}

function trimMarkdownTitle(value) {
  return value
    .replace(/^\s*#+\s*/, "")
    .replace(/[`*_]/g, "")
    .trim();
}

export function titleFromMarkdown(markdown, fallback) {
  const firstHeading = markdown.match(/^#\s+(.+)$/m);
  if (!firstHeading) {
    return fallback;
  }
  return trimMarkdownTitle(firstHeading[1]) || fallback;
}

function titleFromPath(relativeSource) {
  const parsed = path.posix.parse(normalizePath(relativeSource));
  if (parsed.base === "README.md") {
    if (parsed.dir === "docs") {
      return "文档总览";
    }
    if (parsed.dir === "docs-en") {
      return "Documentation Overview";
    }
    return path.posix.basename(parsed.dir);
  }
  return parsed.name
    .split("-")
    .filter(Boolean)
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(" ");
}

function defaultTargetForSource(source) {
  const normalized = normalizePath(source);
  const isEnglish = normalized.startsWith("docs-en/");
  const relative = normalized.replace(/^(docs|docs-en)\//, "");
  const parsed = path.posix.parse(relative);

  if (relative === "README.md") {
    return isEnglish ? "en/reference/index.md" : "reference/index.md";
  }
  if (parsed.base === "README.md") {
    return `${isEnglish ? "en/" : ""}reference/${parsed.dir}/index.md`;
  }
  return `${isEnglish ? "en/" : ""}reference/${relative}`;
}

function defaultDescription(title, source) {
  if (source.startsWith("docs-en/")) {
    return `Automatically synced English ${title} documentation from ${source}.`;
  }
  return `从 ${source} 自动同步生成的 ${title} 文档。`;
}

function defaultOrder(source, index) {
  const normalized = normalizePath(source);
  if (normalized.startsWith("docs/rules/") || normalized.startsWith("docs-en/rules/")) {
    return 600 + index;
  }
  return 900 + index;
}

function defaultSection(source) {
  const normalized = normalizePath(source);
  if (normalized.startsWith("docs/rules/") || normalized.startsWith("docs-en/rules/")) {
    return "rules";
  }
  if (
    normalized.startsWith("docs/getting-started") ||
    normalized.startsWith("docs-en/getting-started")
  ) {
    return "getting-started";
  }
  return "core";
}

function walkMarkdownFiles(rootDir, currentDir = rootDir, results = []) {
  for (const entry of fs.readdirSync(currentDir, { withFileTypes: true })) {
    if (entry.name.startsWith(".")) {
      continue;
    }

    const entryPath = path.join(currentDir, entry.name);
    if (entry.isDirectory()) {
      walkMarkdownFiles(rootDir, entryPath, results);
      continue;
    }

    if (entry.isFile() && entry.name.endsWith(".md")) {
      results.push(normalizePath(path.relative(rootDir, entryPath)));
    }
  }
  return results;
}

export function discoverDocSourcesSync(root = docsRoot) {
  return walkMarkdownFiles(root)
    .map((relative) => `${path.basename(root)}/${relative}`)
    .sort((left, right) => left.localeCompare(right));
}

function createPage({ source, markdown, index }) {
  const normalizedSource = normalizePath(source);
  const override = knownPages.get(normalizedSource) ?? knownEnglishPages.get(normalizedSource) ?? {};
  const target = normalizePath(override.target ?? defaultTargetForSource(normalizedSource));
  const section = override.section ?? defaultSection(normalizedSource);
  const fallbackTitle = override.title ?? titleFromPath(normalizedSource);
  const title = override.title ?? titleFromMarkdown(markdown, fallbackTitle);
  const description = override.description ?? defaultDescription(title, normalizedSource);
  const order = override.order ?? defaultOrder(normalizedSource, index);

  return {
    source: normalizedSource,
    target,
    section,
    title,
    description,
    order,
  };
}

export function buildPagesSync(root = repoRoot) {
  const sourceRoots = [path.join(root, "docs"), path.join(root, "docs-en")].filter((sourceRoot) =>
    fs.existsSync(sourceRoot),
  );
  const sources = sourceRoots.flatMap((sourceRoot) => discoverDocSourcesSync(sourceRoot));
  return sources.map((source, index) => {
    const markdown = fs.readFileSync(path.join(root, source), "utf8");
    return createPage({ source, markdown, index });
  });
}

export function sourceToTargetMap(pages) {
  return new Map(pages.map((page) => [page.source, page.target]));
}

function frontmatter(page) {
  return [
    "---",
    `title: ${quoteYaml(page.title)}`,
    `description: ${quoteYaml(page.description)}`,
    "editLink: false",
    "---",
    "",
    page.source.startsWith("docs-en/")
      ? `> This page is automatically synced from \`${page.source}\`.`
      : `> 此页面由 \`${page.source}\` 自动同步生成。`,
    "",
  ].join("\n");
}

export function toRoutePath(target) {
  const normalized = normalizePath(target);
  if (normalized.endsWith("/index.md") || normalized.endsWith("/index.mdx")) {
    const dir = normalized.replace(/\/index\.mdx?$/, "");
    return dir.length === 0 ? "./" : `${dir}/`;
  }
  return normalized.replace(/\.mdx?$/, "");
}

function routeDirForTarget(target) {
  const normalized = normalizePath(target).replace(/\.mdx?$/, "");
  if (normalized.endsWith("/index")) {
    return normalized.slice(0, -"/index".length) || ".";
  }
  return path.posix.dirname(normalized);
}

export function rewriteMarkdownLinks(markdown, page, targetMap) {
  return markdown.replace(/\]\(([^)#?\s]+\.md)(#[^)]+)?\)/g, (match, rawPath, hash = "") => {
    if (
      rawPath.startsWith("http://") ||
      rawPath.startsWith("https://") ||
      rawPath.startsWith("/")
    ) {
      return match;
    }

    const sourceLink = normalizePath(path.posix.join(path.posix.dirname(page.source), rawPath));
    const mappedTarget = targetMap.get(sourceLink);
    if (!mappedTarget) {
      return match;
    }

    let relativeRoute = normalizePath(
      path.posix.relative(routeDirForTarget(page.target), toRoutePath(mappedTarget)),
    );
    if (!relativeRoute) {
      relativeRoute = ".";
    }
    if (toRoutePath(mappedTarget).endsWith("/") && !relativeRoute.endsWith("/")) {
      relativeRoute = `${relativeRoute}/`;
    }
    const routePath = relativeRoute.startsWith(".")
      ? relativeRoute
      : `./${relativeRoute}`;
    return `](${routePath}${hash})`;
  });
}

async function ensureDir(dir) {
  await fsp.mkdir(dir, { recursive: true });
}

async function listContentFiles(root, current = root, results = []) {
  let entries = [];
  try {
    entries = await fsp.readdir(current, { withFileTypes: true });
  } catch (error) {
    if (error.code === "ENOENT") {
      return results;
    }
    throw error;
  }

  for (const entry of entries) {
    const entryPath = path.join(current, entry.name);
    if (entry.isDirectory()) {
      await listContentFiles(root, entryPath, results);
      continue;
    }
    if (entry.isFile() && (entry.name.endsWith(".md") || entry.name.endsWith(".mdx"))) {
      results.push(entryPath);
    }
  }
  return results;
}

async function removeEmptyDirs(root, current = root) {
  let entries = [];
  try {
    entries = await fsp.readdir(current, { withFileTypes: true });
  } catch (error) {
    if (error.code === "ENOENT") {
      return;
    }
    throw error;
  }

  for (const entry of entries) {
    if (entry.isDirectory()) {
      await removeEmptyDirs(root, path.join(current, entry.name));
    }
  }

  if (current !== root) {
    const remaining = await fsp.readdir(current);
    if (remaining.length === 0) {
      await fsp.rmdir(current);
    }
  }
}

async function cleanGeneratedDocs(root) {
  const files = await listContentFiles(root);
  await Promise.all(
    files.map(async (file) => {
      const content = await fsp.readFile(file, "utf8");
      if (
        content.includes("<!-- Generated from docs/") ||
        /^> 此页面由 `docs\/.+` 自动同步生成。$/m.test(content) ||
        /^> This page is automatically synced from `docs-en\/.+`\.$/m.test(content)
      ) {
        await fsp.unlink(file);
      }
    }),
  );
  await removeEmptyDirs(root);
}

export async function syncDocs({
  root = repoRoot,
  docsOutputRoot = outputRoot,
} = {}) {
  const pages = buildPagesSync(root);
  const targetMap = sourceToTargetMap(pages);
  const targets = new Set();

  for (const page of pages) {
    if (targets.has(page.target)) {
      throw new Error(`Duplicate docs site target: ${page.target}`);
    }
    targets.add(page.target);
  }

  await ensureDir(docsOutputRoot);
  await cleanGeneratedDocs(docsOutputRoot);

  await Promise.all(
    pages.map(async (page) => {
      const sourcePath = path.join(root, page.source);
      const targetPath = path.join(docsOutputRoot, page.target);
      const markdown = rewriteMarkdownLinks(
        await fsp.readFile(sourcePath, "utf8"),
        page,
        targetMap,
      );

      await ensureDir(path.dirname(targetPath));
      await fsp.writeFile(
        targetPath,
        `${frontmatter(page)}${markdown.trim()}\n`,
        "utf8",
      );
    }),
  );

  const generatedAt = path.join(docsOutputRoot, ".generated-at");
  await fsp.writeFile(
    generatedAt,
    `Synced ${pages.length} docs from docs and docs-en\n`,
    "utf8",
  );

  return pages;
}

export function formatCoverageSummary(pages) {
  return pages
    .map((page) => `${page.source} -> ${page.target}`)
    .join("\n");
}
