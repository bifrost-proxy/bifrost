import {
  useState,
  useEffect,
  useLayoutEffect,
  type ReactNode,
  type CSSProperties,
} from "react";
import { Badge, Drawer, theme } from "antd";
import {
  AppstoreOutlined,
  ApiOutlined,
  MoonOutlined,
  SunOutlined,
} from "@ant-design/icons";
import { useLocation } from "react-router-dom";
import { useI18n } from "../../i18n";
import { mobileMenu, viewportInsets } from "./mobileLayout";
import StatusBar from "../StatusBar";
import styles from "./mobile.module.css";

interface Entry {
  key: string;
  label: string;
  icon: ReactNode;
  active: boolean;
  hidden?: boolean;
}
interface Props {
  menu: Entry[];
  unread: number;
  dark: boolean;
  onTheme: () => void;
  onApi: () => void;
  onNavigate: (key: string) => void;
}

export default function MobileNavigation({
  menu,
  unread,
  dark,
  onTheme,
  onApi,
  onNavigate,
}: Props) {
  const { token } = theme.useToken();
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  const location = useLocation();
  useLayoutEffect(() => {
    const viewport = window.visualViewport;
    if (!viewport) return;
    const root = document.documentElement;
    function sync() {
      if (!viewport) return;
      const insets = viewportInsets(window.innerHeight, viewport);
      if (!insets) return;
      root.style.setProperty("--keyboard-inset", insets.bottom + "px");
      root.style.setProperty("--mobile-top", insets.top + "px");
    }
    sync();
    window.addEventListener("pageshow", sync);
    window.addEventListener("resize", sync);
    viewport.addEventListener("resize", sync);
    viewport.addEventListener("scroll", sync);
    return () => {
      window.removeEventListener("pageshow", sync);
      window.removeEventListener("resize", sync);
      viewport.removeEventListener("resize", sync);
      viewport.removeEventListener("scroll", sync);
      root.style.removeProperty("--keyboard-inset");
      root.style.removeProperty("--mobile-top");
    };
  }, []);
  useEffect(() => {
    setOpen(false);
  }, [location.key]);
  const { primary, others } = mobileMenu(menu);
  const selected = others.some((item) => item.active);
  const tokens = {
    "--nav-ink": token.colorTextSecondary,
    "--nav-surface": token.colorBgContainer,
    "--nav-line": token.colorBorderSecondary,
    "--nav-on": token.colorPrimaryText,
    "--nav-fill": token.colorPrimaryBg,
  } as CSSProperties;
  function button(item: Entry) {
    return (
      <button
        key={item.key}
        type="button"
        aria-current={item.active ? "page" : undefined}
        data-nav-key={item.key}
        onClick={() => {
          setOpen(false);
          onNavigate(item.key);
        }}
      >
        {item.icon}
        <span>{item.label}</span>
      </button>
    );
  }
  return (
    <>
      <nav
        aria-label={t("app.navMain")}
        className={styles.bar}
        style={tokens}
        data-testid="mobile-nav"
      >
        {primary.map(button)}
        <button
          type="button"
          aria-expanded={open}
          aria-haspopup="dialog"
          data-testid="mobile-more"
          data-selected={selected || open}
          onClick={() => setOpen(true)}
        >
          <Badge dot={unread > 0}>
            <AppstoreOutlined />
          </Badge>
          <span>{t("common.more")}</span>
        </button>
      </nav>
      <Drawer
        open={open}
        title={t("common.more")}
        placement="bottom"
        forceRender
        height="auto"
        styles={{
          wrapper: { maxHeight: "90dvh" },
          body: {
            paddingBlock: "10px max(12px, env(safe-area-inset-bottom))",
            paddingInline:
              "max(12px, env(safe-area-inset-left)) max(12px, env(safe-area-inset-right))",
          },
        }}
        onClose={() => setOpen(false)}
      >
        <div className={styles.sheet} style={tokens} data-testid="mobile-sheet">
          {others.map(button)}
          <button type="button" onClick={onApi} title={t("app.openApiTooltip")}>
            <ApiOutlined />
            <span>OpenAPI</span>
          </button>
          <button type="button" onClick={onTheme} data-testid="theme-toggle">
            {dark ? <SunOutlined /> : <MoonOutlined />}
            <span>{t(dark ? "app.navLight" : "app.navDark")}</span>
          </button>
        </div>
        <div className={styles.status}>
          <StatusBar />
        </div>
      </Drawer>
    </>
  );
}
