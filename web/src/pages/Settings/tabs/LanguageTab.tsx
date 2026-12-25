import { Card, Radio, Space, Typography } from "antd";
import { useI18n, type Locale } from "../../../i18n";
import { useThemeStore, type ThemeMode } from "../../../stores/useThemeStore";

const { Text } = Typography;

const LANGUAGE_OPTIONS: { value: Locale; label: string }[] = [
  { value: "zh-CN", label: "简体中文" },
  { value: "en", label: "English" },
];

export default function LanguageTab() {
  const { t, locale, setLocale } = useI18n();
  const themeMode = useThemeStore((state) => state.mode);
  const setThemeMode = useThemeStore((state) => state.setMode);

  const themeOptions: { value: ThemeMode; label: string }[] = [
    { value: "system", label: t("settings.themeSystem") },
    { value: "light", label: t("settings.themeLight") },
    { value: "dark", label: t("settings.themeDark") },
  ];

  return (
    <Space direction="vertical" size={16} style={{ width: "100%" }}>
      <Card title={t("settings.languageTitle")} size="small">
        <Space direction="vertical" size={12}>
          <Text type="secondary">{t("settings.languageDescription")}</Text>
          <Radio.Group
            data-testid="settings-language-select"
            optionType="button"
            buttonStyle="solid"
            value={locale}
            options={LANGUAGE_OPTIONS}
            onChange={(event) => setLocale(event.target.value as Locale)}
          />
        </Space>
      </Card>
      <Card title={t("settings.themeTitle")} size="small">
        <Space direction="vertical" size={12}>
          <Text type="secondary">{t("settings.themeDescription")}</Text>
          <Radio.Group
            data-testid="settings-theme-select"
            optionType="button"
            buttonStyle="solid"
            value={themeMode}
            options={themeOptions}
            onChange={(event) => setThemeMode(event.target.value as ThemeMode)}
          />
        </Space>
      </Card>
    </Space>
  );
}
