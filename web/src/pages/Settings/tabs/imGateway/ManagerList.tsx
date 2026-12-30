import { useRef, useState, type ReactNode } from "react";
import { Empty, Pagination, Spin } from "antd";
import styles from "./Manager.module.css";

interface ManagerListProps<T> {
  testId: string;
  items: T[];
  pageSize: number;
  loading: boolean;
  empty: string;
  rowKey: (item: T) => string;
  render: (item: T) => ReactNode;
}

export default function ManagerList<T>({
  testId,
  items,
  pageSize,
  loading,
  empty,
  rowKey,
  render,
}: ManagerListProps<T>) {
  const list = useRef<HTMLDivElement>(null);
  const [page, setPage] = useState(1);
  const current = Math.min(
    page,
    Math.max(1, Math.ceil(items.length / pageSize)),
  );
  const start = (current - 1) * pageSize;

  return (
    <div ref={list} data-testid={testId}>
      <Spin spinning={loading}>
        {items.length ? (
          <ul className={styles.list}>
            {items.slice(start, start + pageSize).map((item) => (
              <li key={rowKey(item)} className={styles.row}>
                {render(item)}
              </li>
            ))}
          </ul>
        ) : (
          <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description={empty} />
        )}
      </Spin>
      <Pagination
        align="end"
        size="small"
        hideOnSinglePage
        showSizeChanger={false}
        responsive
        current={current}
        pageSize={pageSize}
        onChange={(next) => {
          setPage(next);
          list.current?.scrollIntoView({ block: "start" });
        }}
        total={items.length}
      />
    </div>
  );
}
