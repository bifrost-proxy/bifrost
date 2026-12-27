import { useRef, type PointerEvent, type RefObject } from "react";
import PrismBackdropCanvas, {
  type PrismBackdropHandle,
} from "./PrismBackdropCanvas";
import styles from "./index.module.css";

export type PrismRef = RefObject<PrismBackdropHandle | null>;

export function usePrismBackdrop(enabled: boolean, isDark: boolean) {
  const ref = useRef<PrismBackdropHandle>(null);

  function onPointerMove(event: PointerEvent<HTMLElement>) {
    const rect = event.currentTarget.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    ref.current?.setPointerRatio(
      (event.clientX - rect.left) / rect.width,
      (event.clientY - rect.top) / rect.height,
    );
  }

  return {
    ref,
    pointerHandlers: enabled
      ? { onPointerMove, onPointerLeave: () => ref.current?.resetPointer() }
      : undefined,
    backdrop: enabled ? (
      <div
        className={styles.backdrop}
        data-theme={isDark ? "dark" : "light"}
        aria-hidden="true"
      >
        <div className={styles.ambientGrid} />
        <PrismBackdropCanvas ref={ref} isDark={isDark} />
        <div className={styles.vignette} />
      </div>
    ) : null,
  };
}
