import type { CSSProperties, ReactNode } from "react";
import { Link } from "react-router-dom";
import { ArrowLeftOutlined } from "@ant-design/icons";
import { theme } from "antd";
import { useI18n, type TranslationKey } from "../../i18n";
import { isMacDesktopShell } from "../../runtime";
import styles from "./index.module.css";

interface ToolboxBreadcrumbProps {
  title: string;
  parentCrumb?: {
    to: string;
    label: string;
    testId?: string;
  };
}

export function ToolboxBreadcrumb({
  title,
  parentCrumb,
}: ToolboxBreadcrumbProps) {
  const { token } = theme.useToken();
  const { t } = useI18n();

  const cssVars = {
    "--tb-crumb-bg": isMacDesktopShell()
      ? "transparent"
      : token.colorBgContainer,
    "--tb-crumb-border": token.colorBorderSecondary,
    "--tb-crumb-link": token.colorTextSecondary,
    "--tb-crumb-link-hover": token.colorPrimary,
    "--tb-crumb-link-bg": token.colorFillTertiary,
    "--tb-crumb-muted": token.colorTextQuaternary,
    "--tb-crumb-text": token.colorText,
  } as CSSProperties;

  return (
    <nav
      className={styles.bar}
      style={cssVars}
      aria-label={t("toolbox.backToToolbox")}
      data-testid="toolbox-breadcrumb"
    >
      <Link
        to="/toolbox"
        className={styles.backLink}
        data-testid="toolbox-back-link"
      >
        <ArrowLeftOutlined />
        <span>{t("toolbox.backToToolbox")}</span>
      </Link>
      {parentCrumb && (
        <>
          <span className={styles.separator} aria-hidden="true">
            /
          </span>
          <Link
            to={parentCrumb.to}
            className={styles.backLink}
            style={{ marginLeft: 0 }}
            data-testid={parentCrumb.testId}
          >
            {parentCrumb.label}
          </Link>
        </>
      )}
      <span className={styles.separator} aria-hidden="true">
        /
      </span>
      <span className={styles.current} data-testid="toolbox-breadcrumb-current">
        {title}
      </span>
    </nav>
  );
}

interface ToolboxToolLayoutProps {
  titleKey: TranslationKey;
  // Editor panes and Policy own their scroll position. Other tools scroll here.
  scroll: "page" | "panel";
  padded?: boolean;
  children: ReactNode;
}

export function ToolboxToolLayout({
  titleKey,
  scroll,
  padded = false,
  children,
}: ToolboxToolLayoutProps) {
  const { t } = useI18n();
  const bodyClasses = [
    styles.body,
    scroll === "page" ? styles.bodyScroll : "",
    padded ? styles.bodyPadded : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <div className={styles.layout} data-testid="toolbox-tool-layout">
      <ToolboxBreadcrumb title={t(titleKey)} />
      <div className={bodyClasses} data-testid="toolbox-tool-body">
        {children}
      </div>
    </div>
  );
}

export default ToolboxBreadcrumb;
