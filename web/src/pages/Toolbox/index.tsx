import { useCallback, type ReactNode } from "react";
import {
  ApiOutlined,
  AreaChartOutlined,
  AppstoreOutlined,
  BranchesOutlined,
  BugOutlined,
  CodeOutlined,
  DatabaseOutlined,
  DesktopOutlined,
  RobotOutlined,
  SafetyCertificateOutlined,
  ThunderboltOutlined,
} from "@ant-design/icons";
import { useThemeStore } from "../../stores/useThemeStore";
import { useI18n } from "../../i18n";
import { useOutletContext } from "react-router-dom";
import {
  usePrismBackdrop,
  type PrismRef,
} from "../../components/PrismBackdrop";
import ToolboxCard from "./ToolboxCard";
import {
  TOOLBOX_GROUPS,
  type ToolboxAccent,
  type ToolboxToolId,
} from "./toolboxData";
import styles from "./index.module.css";

const TOOL_ICONS: Record<ToolboxToolId, ReactNode> = {
  values: <DatabaseOutlined />,
  scripts: <CodeOutlined />,
  replay: <ThunderboltOutlined />,
  devtools: <BugOutlined />,
  "vpn-client": <SafetyCertificateOutlined />,
  policy: <BranchesOutlined />,
  "remote-invoke": <ApiOutlined />,
  automation: <DesktopOutlined />,
  ai: <RobotOutlined />,
  "view-preview": <AreaChartOutlined />,
  plugins: <AppstoreOutlined />,
};

export default function Toolbox() {
  const { t } = useI18n();
  const resolvedTheme = useThemeStore((state) => state.resolvedTheme);
  const windowPrism = useOutletContext<PrismRef | null>();
  const local = usePrismBackdrop(!windowPrism, resolvedTheme === "dark");
  const prismRef = windowPrism ?? local.ref;

  const handleAccentHover = useCallback(
    (accent: ToolboxAccent) => {
      prismRef.current?.setAccent(accent);
    },
    [prismRef],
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
      {...local.pointerHandlers}
    >
      {local.backdrop}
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
                    <span
                      className={styles.groupAccentBar}
                      aria-hidden="true"
                    />
                    <h2 className={styles.groupTitle}>{t(group.titleKey)}</h2>
                  </div>
                  <span className={styles.groupSubtitle}>
                    {t(group.subtitleKey)}
                  </span>
                </div>

                <div className={styles.grid} data-group={group.id}>
                  {group.tools.map((tool) => (
                    <ToolboxCard
                      key={tool.id}
                      tool={tool}
                      icon={TOOL_ICONS[tool.id]}
                      onAccentHover={handleAccentHover}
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
