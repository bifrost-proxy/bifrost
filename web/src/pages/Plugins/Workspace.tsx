import { useApprovals } from "./Approvals";
import { useEffect, useState } from "react";
import { Alert, Empty, Space, Spin, Tabs, Tag, Typography } from "antd";
import { useNavigate, useParams } from "react-router-dom";
import type { Api, Instance, Detail } from "./model";
import { Content } from "./Content";
import { useI18n } from "../../i18n";
import { useThemeStore } from "../../stores/useThemeStore";
import MemberAccess from "./MemberAccess";
import SkillGuides from "./SkillGuides";

interface Props {
  api: Api;
  item: Instance;
  refresh: () => void;
}
export default function Workspace({ api, item, refresh }: Props) {
  const { locale } = useI18n();
  const mode = useThemeStore((s) => s.resolvedTheme);
  const navigate = useNavigate();
  const { view } = useParams();
  const [detail, setDetail] = useState<Detail>();
  const [error, setError] = useState("");
  const { panel, request } = useApprovals(api, item, detail, refresh, locale);
  useEffect(() => {
    let alive = true;
    api<Detail>({ op: "describe", instance: item.id })
      .then((d) => {
        if (alive) setDetail(d);
      })
      .catch((e) => {
        if (alive) setError(String(e));
      });
    return () => {
      alive = false;
    };
  }, [api, item.id]);
  if (error) return <Alert type="error" title={error} />;
  if (!detail) return <Spin />;
  const selected = detail.views.find((v) => v.id === view) ?? detail.views[0];
  return (
    <>
      <Space wrap>
        <Typography.Title style={{ margin: 0 }} level={3}>
          {item.title}
        </Typography.Title>
        <Tag>
          {item.space} / {item.id}
        </Tag>
        <Tag>v{item.revision}</Tag>
        <MemberAccess detail={detail} />
        {panel}
        <SkillGuides api={api} instance={item.id} />
      </Space>
      {selected ? (
        <>
          <Tabs
            activeKey={selected.id}
            onChange={(key) => navigate("/plugins/" + item.id + "/" + key)}
            items={detail.views.map((v) => ({
              key: v.id,
              label: (
                <Space>
                  {v.title}
                  <Tag color={v.kind === "react" ? "purple" : "cyan"}>
                    {v.kind}
                  </Tag>
                </Space>
              ),
            }))}
          />
          <Content
            locale={locale}
            mode={mode}
            key={
              selected.kind === "tree"
                ? selected.id + ":" + item.revision
                : selected.id
            }
            request={request}
            view={selected}
            detail={detail}
            api={api}
            item={item}
            refresh={refresh}
          />
        </>
      ) : (
        <Empty />
      )}
    </>
  );
}
