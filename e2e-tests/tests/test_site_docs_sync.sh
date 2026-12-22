#!/usr/bin/env bash

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SITE_DIR="$ROOT_DIR/site"
TEMP_DOC="$ROOT_DIR/docs/future-docs-sync-probe.md"
TEMP_TARGET="$SITE_DIR/src/content/docs/reference/future-docs-sync-probe.md"
TEMP_DIST="$SITE_DIR/dist/reference/future-docs-sync-probe.html"
TEMP_EN_DOC="$ROOT_DIR/docs-en/future-docs-sync-probe.md"
TEMP_EN_TARGET="$SITE_DIR/src/content/docs/en/reference/future-docs-sync-probe.md"
TEMP_EN_DIST="$SITE_DIR/dist/en/reference/future-docs-sync-probe.html"
EN_INDEX_DIST="$SITE_DIR/dist/en/reference/index.html"
EN_INSTALL_DIST="$SITE_DIR/dist/en/getting-started/installation.html"
EN_RULE_DIST="$SITE_DIR/dist/en/reference/rules/routing.html"
ZH_SCRIPTING_DIST="$SITE_DIR/dist/reference/scripting.html"
EN_SCRIPTING_DIST="$SITE_DIR/dist/en/reference/scripting.html"
LEGACY_CLI_DIST="$SITE_DIR/dist/reference/getting-started/cli-quick-start/index.html"
DESKTOP_DOWNLOAD_VERSION=$(node -e 'console.log(JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).version)' "$SITE_DIR/desktop-downloads.json")
DESKTOP_DOWNLOAD_TAG="v${DESKTOP_DOWNLOAD_VERSION}"

cleanup() {
  local cleanup_status=0
  rm -f "$TEMP_DOC"
  rm -f "$TEMP_EN_DOC"
  rm -rf "$SITE_DIR/dist"
  pnpm --dir "$SITE_DIR" run docs:sync >/dev/null || cleanup_status=$?
  pnpm --dir "$SITE_DIR" run docs:verify >/dev/null || cleanup_status=$?
  if [[ "$cleanup_status" -ne 0 ]]; then
    echo "Warning: docs sync cleanup failed with status ${cleanup_status}" >&2
  fi
  return 0
}

ensure_site_dependencies() {
  if [[ -x "$SITE_DIR/node_modules/.bin/vitepress" ]]; then
    return 0
  fi

  echo "Installing site dependencies for docs sync E2E..."
  pnpm --dir "$SITE_DIR" install --frozen-lockfile
}

dist_asset_js_contains() {
  local pattern="$1"
  local name_glob="${2:-*.js}"
  local file
  while IFS= read -r -d '' file; do
    if grep -q "$pattern" "$file"; then
      return 0
    fi
  done < <(find "$SITE_DIR/dist/assets" -type f -name "$name_glob" -print0)
  return 1
}

if [[ -e "$TEMP_DOC" ]]; then
  echo "Temporary probe doc already exists: $TEMP_DOC" >&2
  exit 1
fi
if [[ -e "$TEMP_EN_DOC" ]]; then
  echo "Temporary English probe doc already exists: $TEMP_EN_DOC" >&2
  exit 1
fi

trap cleanup EXIT
ensure_site_dependencies

pnpm --dir "$SITE_DIR" run docs:sync
pnpm --dir "$SITE_DIR" run docs:verify

zh_count=$(find "$ROOT_DIR/docs" -type f -name '*.md' | wc -l | tr -d ' ')
en_count=$(find "$ROOT_DIR/docs-en" -type f -name '*.md' | wc -l | tr -d ' ')
generated_zh_count=$(find "$SITE_DIR/src/content/docs" -path "$SITE_DIR/src/content/docs/en" -prune -o -path "$SITE_DIR/src/content/docs/docs/index.md" -prune -o -type f -name '*.md' -print | wc -l | tr -d ' ')
generated_en_count=$(find "$SITE_DIR/src/content/docs/en" -type f -name '*.md' | wc -l | tr -d ' ')
echo "Source docs: zh=${zh_count}, generated_zh=${generated_zh_count}, en=${en_count}, generated_en=${generated_en_count}"
test "$zh_count" = "$generated_zh_count"
test "$en_count" = "$generated_en_count"

node --input-type=module - "$ROOT_DIR" <<'NODE'
import fs from "node:fs";
import path from "node:path";
import { buildPagesSync } from "./site/scripts/docs-sync-lib.mjs";

const root = process.argv[2];
const pages = buildPagesSync(root);
const missing = pages.filter((page) => {
  const target = path.join(root, "site", "src", "content", "docs", page.target);
  return !fs.existsSync(target);
});

if (missing.length > 0) {
  throw new Error(`Missing generated docs targets: ${missing.map((page) => page.source).join(", ")}`);
}

console.log(`Verified ${pages.length} generated docs targets.`);
NODE

cat >"$TEMP_DOC" <<'EOF'
# 中文文档同步测试

此临时文档用于验证新增页面能自动同步。参见[命令行参考](./cli.md)。
EOF

pnpm --dir "$SITE_DIR" run docs:sync
if verify_output=$(pnpm --dir "$SITE_DIR" run docs:verify 2>&1); then
  echo "Docs verification accepted a page without an English translation" >&2
  exit 1
fi
if ! grep -Fq 'missing English counterpart for docs/future-docs-sync-probe.md: docs-en/future-docs-sync-probe.md' <<<"$verify_output"; then
  echo "$verify_output" >&2
  exit 1
fi

cat >"$TEMP_EN_DOC" <<'EOF'
# Future English Docs Probe

This temporary English document verifies that newly added English docs are discovered without editing the site generator.

See [the CLI reference](./cli.md).
EOF

pnpm --dir "$SITE_DIR" run docs:sync
pnpm --dir "$SITE_DIR" run docs:verify

test -f "$TEMP_TARGET"
grep -q '此页面由 `docs/future-docs-sync-probe.md` 自动同步生成。' "$TEMP_TARGET"
grep -q './cli' "$TEMP_TARGET"
test -f "$TEMP_EN_TARGET"
grep -q 'This page is automatically synced from `docs-en/future-docs-sync-probe.md`.' "$TEMP_EN_TARGET"
grep -q '../cli' "$TEMP_EN_TARGET"

pnpm --dir "$SITE_DIR" run build
test -f "$TEMP_DIST"
grep -q '<h1[^>]*>中文文档同步测试' "$TEMP_DIST"
test -f "$TEMP_EN_DIST"
grep -q '<h1[^>]*>Future English Docs Probe' "$TEMP_EN_DIST"
# VitePress embeds both locales' sidebar titles. Check the article text separately.
zh_body='此临时文档用于验证新增页面能自动同步'
en_body='This temporary English document verifies'
grep -Fq "$zh_body" "$TEMP_DIST"
grep -Fq "$en_body" "$TEMP_EN_DIST"
if grep -Fq "$en_body" "$TEMP_DIST" || grep -Fq "$zh_body" "$TEMP_EN_DIST"; then
  echo "Docs probe content appeared in the wrong locale" >&2
  exit 1
fi
test -f "$EN_INDEX_DIST"
test -f "$EN_INSTALL_DIST"
test -f "$EN_RULE_DIST"
test -f "$ZH_SCRIPTING_DIST"
test -f "$EN_SCRIPTING_DIST"
grep -q 'resStreamScript' "$ZH_SCRIPTING_DIST"
grep -q 'Streaming Response Script' "$EN_SCRIPTING_DIST"
grep -q 'transform' "$ZH_SCRIPTING_DIST"
grep -q 'mock' "$ZH_SCRIPTING_DIST"
grep -q 'transform' "$EN_SCRIPTING_DIST"
grep -q 'mock' "$EN_SCRIPTING_DIST"
grep -q '不会先收集完整响应' "$ZH_SCRIPTING_DIST"
grep -q 'without buffering the entire response' "$EN_SCRIPTING_DIST"
grep -q 'timeout_ms' "$ZH_SCRIPTING_DIST"
grep -q 'timeout_ms' "$EN_SCRIPTING_DIST"
grep -q 'href="/bifrost/reference/rules/scripts"' "$ZH_SCRIPTING_DIST"
grep -q 'href="/bifrost/en/reference/rules/scripts"' "$EN_SCRIPTING_DIST"
grep -q 'data-vp-download-target="mac-arm"' "$SITE_DIR/dist/getting-started/installation.html"
grep -q 'data-vp-download-target="mac-intel"' "$SITE_DIR/dist/getting-started/installation.html"
grep -q 'data-vp-download-target="win-x64"' "$SITE_DIR/dist/getting-started/installation.html"
grep -q 'data-vp-download-target="win-arm"' "$SITE_DIR/dist/getting-started/installation.html"
grep -q 'data-vp-download-target="mac-arm"' "$EN_INSTALL_DIST"
node - "$SITE_DIR/dist/getting-started/installation.html" "$EN_INSTALL_DIST" <<'NODE'
const fs = require("node:fs");
const [zhPath, enPath] = process.argv.slice(2);
const extractSidebar = (html) => {
  const match = html.match(/<aside class="VPSidebar"[\s\S]*?<\/aside>/);
  if (!match) throw new Error("VPSidebar not found");
  return match[0];
};
if (extractSidebar(fs.readFileSync(zhPath, "utf8")).includes("桌面版安装与构建")) {
  console.error("Desktop install page must not be listed as a separate Getting Started sidebar item");
  process.exit(1);
}
if (extractSidebar(fs.readFileSync(enPath, "utf8")).includes("Desktop Installation and Build")) {
  console.error("Desktop install page must not be listed as a separate English Getting Started sidebar item");
  process.exit(1);
}
NODE
grep -q 'id="desktop-downloads-data"' "$SITE_DIR/dist/index.html"
grep -q "bifrost-desktop-${DESKTOP_DOWNLOAD_TAG}-aarch64-apple-darwin.dmg" "$SITE_DIR/dist/index.html"
grep -q "bifrost-desktop-${DESKTOP_DOWNLOAD_TAG}-x86_64-pc-windows-msvc.msi" "$SITE_DIR/dist/index.html"
if grep -q 'api.github.com/repos/bifrost-proxy/bifrost/releases/latest' "$SITE_DIR/dist/index.html" || dist_asset_js_contains 'api.github.com/repos/bifrost-proxy/bifrost/releases/latest'; then
  echo "Site must not call GitHub Releases API at runtime for desktop downloads" >&2
  exit 1
fi
grep -q 'A one-stop proxy workbench for the AI era' "$SITE_DIR/dist/index.html"
grep -q 'With AI' "$SITE_DIR/dist/index.html"
grep -q 'bifrost install-skill' "$SITE_DIR/dist/index.html"
grep -q 'Desktop install guide' "$SITE_DIR/dist/index.html"
grep -q 'href="/bifrost/getting-started/desktop"' "$SITE_DIR/dist/index.html"
grep -q 'aria-controls="panel-apps"' "$SITE_DIR/dist/index.html"
grep -q 'data-download-target="mac-arm"' "$SITE_DIR/dist/index.html"
grep -q 'data-download-target="mac-intel"' "$SITE_DIR/dist/index.html"
grep -q 'data-download-target="win-x64"' "$SITE_DIR/dist/index.html"
grep -q 'data-download-target="win-arm"' "$SITE_DIR/dist/index.html"
grep -q 'bifrost start -d' "$SITE_DIR/dist/index.html"
grep -q 'href="/bifrost/docs/"' "$SITE_DIR/dist/index.html"
grep -q 'role="tablist"' "$SITE_DIR/dist/index.html"
grep -q 'data-lang="en"' "$SITE_DIR/dist/index.html"
grep -q 'data-lang="zh"' "$SITE_DIR/dist/index.html"
if grep -q 'bifrost start --no-system-proxy' "$SITE_DIR/dist/index.html"; then
  echo "Static homepage must not default first-run users to --no-system-proxy" >&2
  exit 1
fi
if grep -q '/_astro/' "$SITE_DIR/dist/index.html"; then
  echo "Static homepage must not include Astro runtime assets" >&2
  exit 1
fi
if grep -q 'vitepress-theme-appearance\|VPNav' "$SITE_DIR/dist/index.html"; then
  echo "Static homepage must not include VitePress runtime markers" >&2
  exit 1
fi
test -f "$LEGACY_CLI_DIST"
grep -q '/bifrost/getting-started/cli-quick-start' "$LEGACY_CLI_DIST"
pnpm --dir "$SITE_DIR" run site:verify-links

echo "Site docs sync E2E passed."
