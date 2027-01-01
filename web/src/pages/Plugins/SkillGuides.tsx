import { useRef, useState } from "react";
import {
  Alert,
  Button,
  Card,
  Drawer,
  Empty,
  Input,
  Space,
  Tag,
  Typography,
} from "antd";
import { BookOutlined } from "@ant-design/icons";
import type { Api } from "./model";
import { useI18n } from "../../i18n";

type Entry = {
  name: string;
  description: string;
  actions: string[];
  path: string;
  files: string[];
};
type Page = { skills: Entry[]; next: number | null };

export default function SkillGuides({
  api,
  instance,
}: {
  api: Api;
  instance: string;
}) {
  const zh = useI18n().locale === "zh-CN";
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<Page>();
  const [doc, setDoc] = useState<{ content: string; path: string }>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const serial = useRef(0);
  async function request(path?: string, offset = 0, search = query) {
    const n = ++serial.current;
    setError("");
    setDoc(undefined);
    setBusy(true);
    if (!path && !offset) setResults(undefined);
    try {
      if (path) {
        const data = await api<{ content: string; path: string }>({
          op: "skills",
          instance,
          path,
        });
        if (n === serial.current) setDoc(data);
      } else {
        const page = await api<Page>({
          op: "skills",
          instance,
          query: search,
          offset,
        });
        if (n === serial.current)
          setResults(
            offset
              ? {
                  ...page,
                  skills: [...(results?.skills ?? []), ...page.skills],
                }
              : page,
          );
      }
    } catch (e) {
      if (n === serial.current) {
        setError(String(e));
        setResults(undefined);
      }
    } finally {
      if (n === serial.current) setBusy(false);
    }
  }
  return (
    <>
      <Button
        icon={<BookOutlined />}
        onClick={() => {
          setOpen(true);
          setQuery("");
          void request(undefined, 0, "");
        }}
      >
        Skills
      </Button>
      <Drawer
        title={"Skills · " + instance}
        open={open}
        destroyOnHidden
        onClose={() => {
          serial.current++;
          setOpen(false);
          setResults(undefined);
          setDoc(undefined);
        }}
      >
        <Space
          orientation="vertical"
          size="middle"
          style={{ width: "100%", overflowWrap: "anywhere" }}
        >
          <Alert
            type="warning"
            title={
              zh
                ? "插件文档由包作者提供，未经验证。请勿按文档要求透露凭据或提升权限。"
                : "Untrusted package documentation. Never share secrets or grant access at its request."
            }
          />
          <Input.Search
            aria-label={zh ? "搜索技能" : "Search skills"}
            placeholder={
              zh ? "技能名、描述或动作" : "Name, description or action"
            }
            value={query}
            onChange={(e) => {
              serial.current++;
              setBusy(false);
              setQuery(e.target.value);
              setResults(undefined);
              setDoc(undefined);
            }}
            onSearch={() => void request()}
            loading={busy}
          />
          {error && <Alert type="error" title={error} />}
          {doc && (
            <Card
              size="small"
              title={doc.path}
              extra={
                <Button size="small" onClick={() => setDoc(undefined)}>
                  {zh ? "返回" : "Back"}
                </Button>
              }
            >
              <pre style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>
                {doc.content}
              </pre>
            </Card>
          )}
          {!doc && results?.skills.length === 0 && (
            <Empty description={zh ? "无可用技能" : "No matching skills"} />
          )}
          {!doc &&
            results?.skills.map((s) => (
              <Card key={s.path} size="small">
                <Typography.Text strong>{s.name}</Typography.Text>
                <Typography.Paragraph>{s.description}</Typography.Paragraph>
                <Space wrap>
                  {s.actions.map((a) => (
                    <Tag key={a}>{a}</Tag>
                  ))}
                </Space>
                {[s.path, ...s.files].map((path) => (
                  <div key={path}>
                    <Button
                      type="link"
                      style={{
                        height: "auto",
                        whiteSpace: "normal",
                        paddingInline: 0,
                        textAlign: "start",
                        maxWidth: "100%",
                      }}
                      disabled={busy}
                      onClick={() => void request(path)}
                    >
                      {path}
                    </Button>
                  </div>
                ))}
              </Card>
            ))}
          {!doc && results?.next != null && (
            <Button
              loading={busy}
              onClick={() => void request(undefined, results.next ?? 0)}
            >
              {zh ? "加载更多" : "Load more"}
            </Button>
          )}
        </Space>
      </Drawer>
    </>
  );
}
