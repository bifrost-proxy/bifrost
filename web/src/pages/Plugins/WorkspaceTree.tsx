import type { CSSProperties } from "react";
import { theme } from "antd";

import { TreeView, type Tree } from "../ViewPreview/Tree";
import styles from "./index.module.css";

export default function WorkspaceTree({
  tree,
  locale,
}: {
  tree: Tree;
  locale: string;
}) {
  const { token } = theme.useToken();

  const vars = {
    "--surface": token.colorBgContainer,
    "--well": token.colorFillQuaternary,
    "--border": token.colorBorderSecondary,
    "--ink": token.colorText,
    "--muted": token.colorTextSecondary,
    "--accent": token.colorPrimaryTextHover,
    "--wash": token.colorPrimaryBg,
  } as CSSProperties;
  return (
    <section className={styles.report} style={vars}>
      <TreeView tree={tree} zh={locale === "zh-CN"} />
    </section>
  );
}
