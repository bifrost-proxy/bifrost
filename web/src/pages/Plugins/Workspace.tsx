import { useApprovals } from "./Approvals";
import { useEffect, useState } from "react";
import { Alert, Card, Empty, Space, Spin, Tabs, Tag, Typography } from "antd";
import { useNavigate, useParams } from "react-router-dom";
import {
  nonce,
  type Fields,
  type Instance,
  type Api,
  type Detail,
  type View,
  type Invoke,
  type Receipt,
} from "./model";
import Declarative from "./Declarative";
import MemberAccess from "./MemberAccess";
import SkillGuides from "./SkillGuides";
import Sandbox from "./Sandbox";

interface Props {
  api: Api;
  item: Instance;
  refresh: () => void;
}
export default function Workspace({ api, item, refresh }: Props) {
  const navigate = useNavigate();
  const { view } = useParams();
  const [detail, setDetail] = useState<Detail>();
  const [error, setError] = useState("");
  const { panel, request } = useApprovals(api, item, detail, refresh);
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
            key={selected.id}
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
function Content({
  request,
  api,
  item,
  view,
  detail,
  refresh,
}: Props & { request: Invoke; view: View; detail: Detail }) {
  const [data, setData] = useState<Fields>();
  const [error, setError] = useState("");
  const { id, revision, generation } = item;
  useEffect(() => {
    let alive = true;
    api<Receipt>({
      op: "run",
      instance: id,
      action: view.query,
      input: {},
      generation,
    })
      .then((r) => {
        if (alive) {
          setError("");
          setData(r.output);
        }
      })
      .catch((e) => {
        if (alive) {
          setError(String(e));
          setData(undefined);
        }
      });
    return () => {
      alive = false;
    };
  }, [api, id, generation, view.query, revision]);
  const run: Invoke = async (action, input) => {
    const info = detail.actions.find((a) => a.id === action);
    if (!info || !view.actions.includes(action))
      throw Error("Action unavailable");
    try {
      if (detail.approvals?.some((r) => r.action === action && r.can_request))
        return await request(action, input);
      return await api<Receipt>({
        op: "run",
        instance: id,
        action,
        input,
        generation,
        ...(info.mode === "write" ? { key: nonce(), revision } : {}),
      });
    } finally {
      refresh();
    }
  };
  if (error) return <Alert type="error" title={error} />;
  if (!data) return <Spin />;
  return view.kind === "react" ? (
    <Card>
      <Sandbox view={view} data={data} code={detail.react} run={run} />
    </Card>
  ) : (
    <Declarative view={view} data={data} actions={detail.actions} run={run} />
  );
}
