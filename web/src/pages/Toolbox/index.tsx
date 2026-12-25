import { useCallback, useRef, type PointerEvent, type ReactNode } from "react";
import {
  ApiOutlined,
  BranchesOutlined,
  BugOutlined,
  CodeOutlined,
  DatabaseOutlined,
  RobotOutlined,
  SoundOutlined,
  ThunderboltOutlined,
} from "@ant-design/icons";
import { useThemeStore } from "../../stores/useThemeStore";
import { useI18n } from "../../i18n";
import IonFieldCanvas, { type IonFieldHandle } from "./IonFieldCanvas";
import ToolboxCard from "./ToolboxCard";
import { TOOLBOX_GROUPS, type ToolboxAccent, type ToolboxToolId } from "./toolboxData";
import styles from "./index.module.css";

const TOOL_ICONS: Record<ToolboxToolId, ReactNode> = {
  values: <DatabaseOutlined />,
  scripts: <CodeOutlined />,
  replay: <ThunderboltOutlined />,
  devtools: <BugOutlined />,
  policy: <BranchesOutlined />,
  "remote-invoke": <ApiOutlined />,
  ai: <RobotOutlined />,
  asr: <SoundOutlined />,
};

export default function Toolbox() {
  const { t } = useI18n();
  const resolvedTheme = useThemeStore((state) => state.resolvedTheme);
  const isDark = resolvedTheme === "dark";
  const ionFieldRef = useRef<IonFieldHandle | null>(null);

  const handlePagePointerMove = useCallback(
    (event: PointerEvent<HTMLElement>) => {
      ionFieldRef.current?.setPointer(event.clientX, event.clientY);
    },
    [],
  );

  const handlePagePointerLeave = useCallback(() => {
    ionFieldRef.current?.clearPointer();
  }, []);

  const handlePointerBurst = useCallback(
    (
      clientX: number,
      clientY: number,
      accent: ToolboxAccent,
      count?: number,
    ) => {
      ionFieldRef.current?.emitHoverBurst(clientX, clientY, accent, count);
    },
    [],
  );

  const handleCardEnter = useCallback(
    (rect: DOMRect, accent: ToolboxAccent) => {
      ionFieldRef.current?.emitCardEdgeIons(rect, accent, 14);
    },
    [],
  );

  const totalTools = TOOLBOX_GROUPS.reduce(
    (sum, group) => sum + group.tools.length,
    0,
  );

  return (
    <main
      className={styles.page}
      data-theme={resolvedTheme}
      data-testid="toolbox-page"
      onPointerMove={handlePagePointerMove}
      onPointerLeave={handlePagePointerLeave}
    >
      <div className={styles.backdrop} aria-hidden="true">
        <div className={styles.aurora} />
        <div className={styles.techGrid} />
      </div>

      <IonFieldCanvas ref={ionFieldRef} isDark={isDark} />

      <div className={styles.scrollArea}>
        <div className={styles.container}>
        <header className={styles.header}>
          <div className={styles.headerText}>
            <div className={styles.titleRow}>
              <h1 className={styles.title}>{t("toolbox.title")}</h1>
              <span className={styles.hubBadge}>
                <span className={styles.hubBadgeDot} aria-hidden="true" />
                {totalTools} TOOLS
              </span>
            </div>
            <p className={styles.subtitle}>{t("toolbox.subtitle")}</p>
          </div>
        </header>

        <div className={styles.groups}>
          {TOOLBOX_GROUPS.map((group) => (
            <section
              key={group.id}
              className={styles.groupSection}
              data-testid={`toolbox-group-${group.id}`}
            >
              <div className={styles.groupHeader}>
                <div className={styles.groupTitleWrap}>
                  <span className={styles.groupAccentBar} aria-hidden="true" />
                  <h2 className={styles.groupTitle}>{t(group.titleKey)}</h2>
                </div>
                <span className={styles.groupSubtitle}>
                  {t(group.subtitleKey)}
                </span>
              </div>

              <div className={styles.grid}>
                {group.tools.map((tool) => (
                  <ToolboxCard
                    key={tool.id}
                    tool={tool}
                    icon={TOOL_ICONS[tool.id]}
                    onPointerBurst={handlePointerBurst}
                    onCardEnter={handleCardEnter}
                  />
                ))}
              </div>
            </section>
          ))}
        </div>
        </div>
      </div>
    </main>
  );
}
