import { lazy, Suspense, useState, type CSSProperties } from "react";
import { theme } from "antd";

import { TreeView, type Tree } from "../ViewPreview/Tree";
import styles from "./index.module.css";

const AnimatedReport = lazy(() => import("./AnimatedReport"));
export default function WorkspaceTree({
  tree,
  locale,
}: {
  tree: Tree;
  locale: string;
}) {
  const { token } = theme.useToken();
  const [visible, setVisible] = useState(tree);
  const [svg, setSvg] = useState(false);
  const zh = locale === "zh-CN";

  const vars = {
    "--surface": token.colorBgContainer,
    "--well": token.colorFillQuaternary,
    "--border": token.colorBorderSecondary,
    "--ink": token.colorText,
    "--muted": token.colorTextSecondary,
    "--accent": token.colorPrimaryText,
    "--wash": token.colorPrimaryBg,
  } as CSSProperties;
  return (
    <section className={styles.report} style={vars}>
      <div
        className={styles.tools}
        role="group"
        aria-label={zh ? "报表格式" : "Report format"}
      >
        <button aria-pressed={!svg} onClick={() => setSvg(false)}>
          {zh ? "标准视图" : "Standard"}
        </button>
        <button aria-pressed={svg} onClick={() => setSvg(true)}>
          {zh ? "动态 SVG" : "Animated SVG"}
        </button>
      </div>
      {svg ? (
        <Suspense fallback={<p>{zh ? "正在排版…" : "Preparing…"}</p>}>
          <AnimatedReport
            tree={visible}
            zh={zh}
            dark={token.colorBgBase === "#000"}
          />
        </Suspense>
      ) : (
        <TreeView onDraft={setVisible} tree={visible} zh={zh} />
      )}
    </section>
  );
}
