import { useState, useRef, useCallback, useEffect } from "react";
import type { ReactNode, CSSProperties } from "react";
import { useCompactWorkspace } from "../Layout/mobileLayout";
import { useI18n } from "../../i18n";
import { Segmented, theme } from "antd";
import { isMacDesktopShell } from "../../runtime";

interface SplitPaneProps {
  left: ReactNode;
  right: ReactNode;
  defaultLeftWidth?: string;
  minLeftWidth?: number;
  minRightWidth?: number;
  transparentLeftOnMacDesktop?: boolean;
  selection?: string | null;
  workspace?: "editor" | "composer" | "history";
}

export default function SplitPane({
  left,
  right,
  defaultLeftWidth = "60%",
  minLeftWidth = 200,
  minRightWidth = 300,
  transparentLeftOnMacDesktop = false,
  selection,
  workspace = "editor",
}: SplitPaneProps) {
  const { token } = theme.useToken();
  const { t } = useI18n();
  const mobile = useCompactWorkspace();
  const [panel, setPanel] = useState<"list" | "detail">("list");
  useEffect(() => {
    if (selection || workspace !== "editor") setPanel("detail");
  }, [selection, workspace]);
  useEffect(() => {
    const frame = window.requestAnimationFrame(() => {
      window.dispatchEvent(new Event("resize"));
    });
    return () => window.cancelAnimationFrame(frame);
  }, [mobile, panel]);
  const macLeftTransparency =
    transparentLeftOnMacDesktop && isMacDesktopShell();
  const paneBackground = token.colorBgContainer;
  const containerRef = useRef<HTMLDivElement>(null);
  const [leftWidth, setLeftWidth] = useState<string>(defaultLeftWidth);
  const [isDragging, setIsDragging] = useState(false);
  const [isHovering, setIsHovering] = useState(false);

  const styles: Record<string, CSSProperties> = {
    container: {
      display: "flex",
      width: "100%",
      height: "100%",
      overflow: "hidden",
      backgroundColor: macLeftTransparency ? "transparent" : paneBackground,
    },
    leftPane: {
      height: "100%",
      overflow: "auto",
      flexShrink: 0,
      backgroundColor: macLeftTransparency ? "transparent" : paneBackground,
    },
    rightPane: {
      flex: 1,
      height: "100%",
      overflow: "auto",
      minWidth: 0,
      backgroundColor: paneBackground,
    },
    divider: {
      width: 4,
      cursor: "col-resize",
      backgroundColor: token.colorBorderSecondary,
      flexShrink: 0,
      transition: "background-color 0.2s",
    },
    dividerHover: {
      backgroundColor: token.colorPrimary,
    },
  };

  const handleMouseDown = useCallback((e: React.MouseEvent) => {
    e.preventDefault();
    setIsDragging(true);
  }, []);

  const handleMouseMove = useCallback(
    (e: MouseEvent) => {
      if (!isDragging || !containerRef.current) return;

      const containerRect = containerRef.current.getBoundingClientRect();
      const containerWidth = containerRect.width;
      const newLeftWidth = e.clientX - containerRect.left;

      const maxLeftWidth = containerWidth - minRightWidth - 4;

      if (newLeftWidth >= minLeftWidth && newLeftWidth <= maxLeftWidth) {
        setLeftWidth(`${newLeftWidth}px`);
      }
    },
    [isDragging, minLeftWidth, minRightWidth],
  );

  const handleMouseUp = useCallback(() => {
    setIsDragging(false);
  }, []);

  useEffect(() => {
    if (isDragging) {
      document.addEventListener("mousemove", handleMouseMove);
      document.addEventListener("mouseup", handleMouseUp);
      document.body.style.cursor = "col-resize";
      document.body.style.userSelect = "none";
    }

    return () => {
      document.removeEventListener("mousemove", handleMouseMove);
      document.removeEventListener("mouseup", handleMouseUp);
      document.body.style.cursor = "";
      document.body.style.userSelect = "";
    };
  }, [isDragging, handleMouseMove, handleMouseUp]);

  const dividerStyle: CSSProperties = {
    ...styles.divider,
    ...(isHovering || isDragging ? styles.dividerHover : {}),
  };

  return (
    <div
      ref={containerRef}
      style={{ ...styles.container, flexDirection: mobile ? "column" : "row" }}
    >
      {mobile && (
        <div style={{ padding: "4px 10px 6px" }} data-testid="mobile-panes">
          <Segmented<"list" | "detail">
            block
            value={panel}
            onChange={setPanel}
            options={[
              {
                value: "list",
                label: t(
                  workspace === "editor"
                    ? "app.paneList"
                    : "app.paneCollections",
                ),
              },
              {
                value: "detail",
                label: t(
                  workspace === "history"
                    ? "app.paneHistory"
                    : workspace === "editor"
                      ? "app.paneEditor"
                      : "app.paneRequest",
                ),
              },
            ]}
          />
        </div>
      )}
      <div
        key="left"
        style={{
          ...styles.leftPane,
          width: mobile ? "100%" : leftWidth,
          ...(mobile && {
            display: panel === "list" ? "block" : "none",
            flex: 1,
            minHeight: 0,
          }),
        }}
      >
        {left}
      </div>
      <div
        style={{ ...dividerStyle, display: mobile ? "none" : undefined }}
        onMouseDown={handleMouseDown}
        onMouseEnter={() => setIsHovering(true)}
        onMouseLeave={() => setIsHovering(false)}
      />
      <div
        key="right"
        className={mobile ? "mobile-editor" : undefined}
        style={{
          ...styles.rightPane,
          ...(mobile && {
            display: panel === "detail" ? "block" : "none",
            minHeight: 0,
          }),
        }}
      >
        {right}
      </div>
    </div>
  );
}
