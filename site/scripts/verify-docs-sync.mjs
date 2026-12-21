import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";

import { buildPagesSync, outputRoot, repoRoot } from "./docs-sync-lib.mjs";

export function collectDocsSyncErrors({ root = repoRoot, docsOutputRoot = outputRoot } = {}) {
  const pages = buildPagesSync(root);
  const errors = [];

  for (const page of pages) {
    const targetPath = path.join(docsOutputRoot, page.target);
    if (!fs.existsSync(targetPath)) {
      errors.push(`missing generated target for ${page.source}: ${page.target}`);
      continue;
    }

    const content = fs.readFileSync(targetPath, "utf8");
    const marker = page.source.startsWith("docs-en/")
      ? `> This page is automatically synced from \`${page.source}\`.`
      : `> 此页面由 \`${page.source}\` 自动同步生成。`;
    if (!content.includes(marker)) {
      errors.push(`generated target does not record source ${page.source}: ${page.target}`);
    }
  }

  const sources = new Set(pages.map((page) => page.source));
  const targets = new Set();
  for (const page of pages) {
    if (page.source.startsWith("docs/")) {
      const englishSource = page.source.replace(/^docs\//, "docs-en/");
      if (!sources.has(englishSource)) {
        errors.push(`missing English counterpart for ${page.source}: ${englishSource}`);
      }
    } else if (page.source.startsWith("docs-en/")) {
      const chineseSource = page.source.replace(/^docs-en\//, "docs/");
      if (!sources.has(chineseSource)) {
        errors.push(`missing Chinese counterpart for ${page.source}: ${chineseSource}`);
      }
    }
    if (targets.has(page.target)) {
      errors.push(`duplicate generated target: ${page.target}`);
    }
    targets.add(page.target);
  }

  return { pages, errors };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const { pages, errors } = collectDocsSyncErrors();
  if (errors.length > 0) {
    console.error("Docs sync verification failed:");
    for (const error of errors) {
      console.error(`- ${error}`);
    }
    process.exit(1);
  }
  console.log(`Docs sync verification passed for ${pages.length} docs pages.`);
}
