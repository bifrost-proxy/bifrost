import { useState, type DragEvent } from "react";
import { useTrafficColumnStore } from "../../stores/useTrafficColumnStore";
import { moveColumn, type ColumnKey } from "./trafficColumns";

export function useColumnDrag(
  direction: "horizontal" | "vertical",
  color: string,
) {
  const [dragging, setDragging] = useState<ColumnKey>();
  const [target, setTarget] = useState<{ key: ColumnKey; after: boolean }>();
  const horizontal = direction === "horizontal";

  function dragEnd() {
    setDragging(undefined);
    setTarget(undefined);
  }

  function isAfter(event: DragEvent<HTMLElement>) {
    const rect = event.currentTarget.getBoundingClientRect();
    return horizontal
      ? event.clientX > rect.left + rect.width / 2
      : event.clientY > rect.top + rect.height / 2;
  }

  function sourceProps(key: ColumnKey) {
    return {
      draggable: true,
      onDragStart(event: DragEvent<HTMLElement>) {
        event.dataTransfer.effectAllowed = "move";
        event.dataTransfer.setData("application/x-bifrost-column", key);
        setDragging(key);
      },
      onDragEnd: dragEnd,
    };
  }

  function targetProps(key: ColumnKey) {
    return {
      onDragOver(event: DragEvent<HTMLElement>) {
        if (!dragging) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = "move";
        if (key === dragging) {
          setTarget(undefined);
          return;
        }
        const after = isAfter(event);
        if (target?.key !== key || target.after !== after)
          setTarget({ key, after });
      },
      onDrop(event: DragEvent<HTMLElement>) {
        if (!dragging) return;
        event.preventDefault();
        const { columns, setColumns } = useTrafficColumnStore.getState();
        const next = moveColumn(columns, dragging, key, isAfter(event));
        if (next !== columns) setColumns(next);
        dragEnd();
      },
    };
  }

  function indicator(key: ColumnKey) {
    if (target?.key !== key) return undefined;
    const offset = target.after ? "-2px" : "2px";
    return `inset ${horizontal ? offset + " 0" : "0 " + offset} ${color}`;
  }

  return { sourceProps, targetProps, indicator };
}
