import { useNavigate, useLocation } from "react-router-dom";
import { Badge, Tooltip, theme } from "antd";
import {
  ApiOutlined,
  BellOutlined,
  DashboardOutlined,
  FileTextOutlined,
  GlobalOutlined,
  LineChartOutlined,
  MoonOutlined,
  SettingOutlined,
  SunOutlined,
  ToolOutlined,
} from "@ant-design/icons";
import { useEffect, type CSSProperties } from "react";
import { useThemeStore } from "../../stores/useThemeStore";
import { useNotificationStore } from "../../stores/useNotificationStore";
import { isToolboxRoute } from "../../pages/Toolbox/toolboxData";
import { useI18n } from "../../i18n";

interface MenuItem {
  key: string;
  icon: React.ReactNode;
  label: string;
}

export default function IconSidebar() {
  const { t } = useI18n();
  const navigate = useNavigate();
  const location = useLocation();
  const { token } = theme.useToken();
  const resolvedTheme = useThemeStore((state) => state.resolvedTheme);
  const setThemeMode = useThemeStore((state) => state.setMode);
  const isDark = resolvedTheme === "dark";
  const { unreadCount, fetchUnreadCount } = useNotificationStore();

  useEffect(() => {
    fetchUnreadCount();
    const timer = setInterval(fetchUnreadCount, 5000);
    return () => clearInterval(timer);
  }, [fetchUnreadCount]);

  const menuItems: MenuItem[] = [
    { key: "/activity", icon: <DashboardOutlined />, label: t("app.navActivity") },
    { key: "/traffic", icon: <GlobalOutlined />, label: t("app.navTraffic") },
    { key: "/rules", icon: <FileTextOutlined />, label: t("app.navRules") },
    { key: "/observe", icon: <LineChartOutlined />, label: t("app.navObserve") },
    { key: "/toolbox", icon: <ToolOutlined />, label: t("app.navToolbox") },
    { key: "/settings", icon: <SettingOutlined />, label: t("app.navSettings") },
  ];

  const handleThemeToggle = () => {
    setThemeMode(isDark ? "light" : "dark");
  };

  const handleOpenApiClick = () => {
    window.open("/_bifrost/swagger", "_blank", "noopener,noreferrer");
  };

  const isActive = (key: string) => {
    if (key === "/activity" && location.pathname === "/") return true;
    if (key === "/rules") {
      return (
        location.pathname === "/rules" ||
        location.pathname.startsWith("/rules/") ||
        location.pathname === "/groups" ||
        location.pathname.startsWith("/groups/")
      );
    }
    if (key === "/toolbox") {
      return isToolboxRoute(location.pathname);
    }
    return location.pathname === key || location.pathname.startsWith(key + "/");
  };

  const isNotificationsActive =
    location.pathname === "/notifications" ||
    location.pathname.startsWith("/notifications/");

  const styles: Record<string, CSSProperties> = {
    sidebar: {
      width: 48,
      height: "100vh",
      backgroundColor: token.colorBgContainer,
      borderRight: `1px solid ${token.colorBorderSecondary}`,
      display: "flex",
      flexDirection: "column",
      alignItems: "center",
      paddingTop: 8,
    },
    menuItem: {
      width: 48,
      height: 48,
      display: "flex",
      alignItems: "center",
      justifyContent: "center",
      cursor: "pointer",
      fontSize: 18,
      color: token.colorTextSecondary,
      position: "relative",
      transition: "all 0.2s",
    },
    menuItemActive: {
      color: token.colorPrimary,
      backgroundColor: token.colorPrimaryBg,
    },
    activeBorder: {
      position: "absolute",
      left: 0,
      top: 8,
      bottom: 8,
      width: 3,
      backgroundColor: token.colorPrimary,
      borderRadius: "0 2px 2px 0",
    },
    bottomAction: {
      width: 34,
      height: 34,
      display: "flex",
      alignItems: "center",
      justifyContent: "center",
      cursor: "pointer",
      fontSize: 16,
      borderRadius: 8,
      marginBottom: 6,
      color: token.colorTextSecondary,
      transition: "all 0.2s",
    },
  };

  return (
    <div style={styles.sidebar}>
      {menuItems.map((item) => {
        const active = isActive(item.key);
        return (
          <Tooltip key={item.key} title={item.label} placement="right">
            <div
              style={{
                ...styles.menuItem,
                ...(active ? styles.menuItemActive : {}),
              }}
              onClick={() => navigate(item.key)}
            >
              {active && <div style={styles.activeBorder as CSSProperties} />}
              {item.icon}
            </div>
          </Tooltip>
        );
      })}
      <Tooltip title={t("app.navNotifications")} placement="right">
        <div
          style={{
            ...styles.bottomAction,
            marginTop: "auto",
            ...(isNotificationsActive ? styles.menuItemActive : {}),
          }}
          onClick={() => navigate("/notifications")}
        >
          {unreadCount > 0 ? (
            <Badge count={unreadCount} size="small" offset={[4, -4]}>
              <BellOutlined />
            </Badge>
          ) : (
            <BellOutlined />
          )}
        </div>
      </Tooltip>
      <Tooltip title={t("app.openApiTooltip")} placement="right">
        <div style={styles.bottomAction} onClick={handleOpenApiClick}>
          <ApiOutlined />
        </div>
      </Tooltip>
      <Tooltip
        title={isDark ? t("app.switchToLight") : t("app.switchToDark")}
        placement="right"
      >
        <div
          data-testid="theme-toggle"
          style={{
            marginBottom: 8,
            width: 34,
            height: 34,
            display: "flex",
            alignItems: "center",
            justifyContent: "center",
            cursor: "pointer",
            fontSize: 16,
            borderRadius: "50%",
            color: isDark ? "#facc15" : "#64748b",
            background: isDark
              ? "rgba(250, 204, 21, 0.12)"
              : "rgba(100, 116, 139, 0.1)",
            transition: "all 0.3s",
          }}
          onClick={handleThemeToggle}
        >
          {isDark ? <SunOutlined /> : <MoonOutlined />}
        </div>
      </Tooltip>
    </div>
  );
}
