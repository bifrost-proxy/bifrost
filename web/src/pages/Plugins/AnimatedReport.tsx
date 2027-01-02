import { useEffect, useMemo, useRef, useState } from "react";
import type { Tree } from "../ViewPreview/Tree";
import { browserMeasure, compose, Drawing } from "./reportSvg";
import styles from "./index.module.css";

export default function AnimatedReport({
  tree,
  dark,
  zh,
}: {
  tree: Tree;
  dark: boolean;
  zh: boolean;
}) {
  const wrap = useRef<HTMLDivElement>(null);
  const svg = useRef<SVGSVGElement>(null);
  const [width, setWidth] = useState(0);
  const [index, setIndex] = useState(0);
  const [version, restart] = useState(0);
  const [still, stop] = useState(false);
  const [media] = useState(() =>
    matchMedia("(prefers-reduced-motion: reduce)"),
  );
  const [reduced, setReduced] = useState(media.matches);
  const motion = !reduced && !still;
  useEffect(() => {
    const observer = new ResizeObserver(([entry]) =>
      setWidth(Math.min(640, Math.floor(entry.contentRect.width))),
    );
    observer.observe(wrap.current!);
    const change = () => setReduced(media.matches);
    media.addEventListener("change", change);
    return () => {
      observer.disconnect();
      media.removeEventListener("change", change);
    };
  }, [media]);
  const pages = useMemo(() => {
    try {
      return width
        ? compose(tree, width, dark, motion, browserMeasure())
        : null;
    } catch {
      return null;
    }
  }, [tree, width, dark, motion]);
  const at = Math.min(index, (pages?.length ?? 1) - 1);
  function download() {
    if (!svg.current) return;
    const source = new XMLSerializer().serializeToString(svg.current);
    const blob = new Blob([source], { type: "image/svg+xml;charset=utf-8" });
    const link = document.createElement("a");
    link.download = "report-" + (at + 1) + ".svg";
    link.href = URL.createObjectURL(blob);
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
  }
  return (
    <div ref={wrap} className={styles.drawing}>
      {pages ? (
        <>
          <div className={styles.tools}>
            {reduced ? (
              <span>{zh ? "已按系统设置减少动态" : "Reduced motion"}</span>
            ) : (
              <>
                <button
                  onClick={() => {
                    stop(false);
                    restart((v) => v + 1);
                  }}
                >
                  {zh ? "重播" : "Replay"}
                </button>
                <button disabled={still} onClick={() => stop(true)}>
                  {zh ? "跳至结果" : "Skip animation"}
                </button>
              </>
            )}
            <button onClick={download}>
              {zh ? (motion ? "保存动图 SVG" : "保存静态 SVG") : "Save SVG"}
            </button>
          </div>
          {pages.length > 1 && (
            <div className={styles.tools}>
              <button disabled={!at} onClick={() => setIndex(at - 1)}>
                {zh ? "上一页" : "Previous"}
              </button>
              <span aria-live="polite">
                {at + 1} / {pages.length}
              </span>
              <button
                disabled={at === pages.length - 1}
                onClick={() => setIndex(at + 1)}
              >
                {zh ? "下一页" : "Next"}
              </button>
            </div>
          )}
          <Drawing
            key={[at, version, motion, width].join("-")}
            page={pages[at]}
            width={width}
            title={tree.title}
            svg={svg}
          />
        </>
      ) : width > 0 ? (
        <p role="status">
          {zh
            ? "当前布局或内容超出 SVG 支持范围，请切回标准视图查看完整数据。"
            : "Use the standard view for this layout or size."}
        </p>
      ) : null}
    </div>
  );
}
