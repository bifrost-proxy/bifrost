import { lazy, Suspense, useEffect, useState } from "react";
import { Alert, Spin } from "antd";
import {
  nonce,
  type Fields,
  type Instance,
  type Api,
  type Detail,
  type Invoke,
  type View,
  type Receipt,
} from "./model";
import type { Tree } from "../ViewPreview/Tree";
import Declarative from "./Declarative";
const Sandbox = lazy(() => import("./Sandbox"));
const WorkspaceTree = lazy(() => import("./WorkspaceTree"));
interface Props {
  api: Api;
  item: Instance;
  refresh: () => void;
}
export function Content({
  locale,
  mode,
  standalone,
  request,
  api,
  item,
  view,
  detail,
  refresh,
}: Props & {
  locale: string;
  mode: string;
  standalone?: boolean;
  request: Invoke;
  view: View;
  detail: Detail;
}) {
  const [data, setData] = useState<Fields>();
  const [error, setError] = useState("");
  const { id, revision, generation } = item;
  useEffect(() => {
    let alive = true;
    api<Receipt>({
      ...(view.kind === "tree"
        ? { op: "view", view: view.id }
        : { op: "run", action: view.query, input: {} }),
      instance: id,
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
  }, [api, id, generation, view.query, view.kind, view.id, revision]);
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
  if (view.kind === "tree")
    return (
      <>
        <Suspense fallback={<Spin />}>
          <WorkspaceTree
            locale={locale}
            key={revision}
            tree={data.tree as Tree}
          />
        </Suspense>
        <Declarative
          view={view}
          data={data}
          actions={detail.actions}
          run={run}
        />
      </>
    );
  return view.kind === "react" ? (
    <Suspense fallback={<Spin />}>
      <Sandbox
        mode={mode}
        locale={locale}
        standalone={standalone}
        view={view}
        data={data}
        code={detail.react}
        run={run}
      />
    </Suspense>
  ) : (
    <Declarative view={view} data={data} actions={detail.actions} run={run} />
  );
}
