import { useRef, type PointerEvent, type ReactNode } from "react";
import { Link } from "react-router-dom";
import { ArrowRightOutlined } from "@ant-design/icons";
import type { ToolboxToolItem } from "./toolboxData";
import { useI18n } from "../../i18n";
import styles from "./index.module.css";

interface ToolboxCardProps {
  tool: ToolboxToolItem;
  icon: ReactNode;
  onPointerBurst: (
    clientX: number,
    clientY: number,
    accent: ToolboxToolItem["accent"],
    count?: number,
  ) => void;
  onCardEnter: (rect: DOMRect, accent: ToolboxToolItem["accent"]) => void;
}

const MOVE_EMIT_INTERVAL_MS = 32;

export default function ToolboxCard({
  tool,
  icon,
  onPointerBurst,
  onCardEnter,
}: ToolboxCardProps) {
  const { t } = useI18n();
  const cardRef = useRef<HTMLAnchorElement | null>(null);
  const lastEmitRef = useRef(0);
  const title = t(tool.titleKey);
  const description = t(tool.descriptionKey);

  const updatePointerVars = (clientX: number, clientY: number) => {
    const el = cardRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    el.style.setProperty("--mx", `${clientX - rect.left}px`);
    el.style.setProperty("--my", `${clientY - rect.top}px`);
  };

  const handlePointerEnter = (event: PointerEvent<HTMLAnchorElement>) => {
    const el = cardRef.current;
    if (!el) return;
    updatePointerVars(event.clientX, event.clientY);
    el.dataset.hovered = "true";
    onPointerBurst(event.clientX, event.clientY, tool.accent, 9);
    onCardEnter(el.getBoundingClientRect(), tool.accent);
  };

  const handlePointerMove = (event: PointerEvent<HTMLAnchorElement>) => {
    updatePointerVars(event.clientX, event.clientY);
    const now = performance.now();
    if (now - lastEmitRef.current >= MOVE_EMIT_INTERVAL_MS) {
      lastEmitRef.current = now;
      onPointerBurst(event.clientX, event.clientY, tool.accent, 2);
    }
  };

  const handlePointerLeave = () => {
    const el = cardRef.current;
    if (!el) return;
    delete el.dataset.hovered;
  };

  return (
    <Link
      ref={cardRef}
      to={tool.to}
      className={styles.card}
      data-accent={tool.accent}
      data-testid={`toolbox-card-${tool.id}`}
      aria-label={t("toolbox.openToolAria", { title })}
      onPointerEnter={handlePointerEnter}
      onPointerMove={handlePointerMove}
      onPointerLeave={handlePointerLeave}
    >
      <span className={styles.cardBorderGlow} aria-hidden="true" />
      <span className={styles.cardSpotlight} aria-hidden="true" />
      <span className={styles.cardShimmer} aria-hidden="true" />

      <div className={styles.cardInner}>
        <div className={styles.cardTop}>
          <span className={styles.cardIcon} aria-hidden="true">
            {icon}
          </span>
          <div className={styles.cardTopRight}>
            <span className={styles.cardTag}>{tool.tag}</span>
            <ArrowRightOutlined className={styles.cardArrow} aria-hidden="true" />
          </div>
        </div>

        <div className={styles.cardBody}>
          <h3 className={styles.cardTitle}>{title}</h3>
          <p className={styles.cardDescription}>{description}</p>
        </div>

        <div className={styles.cardFooter}>
          <span className={styles.cardRoute}>{tool.to}</span>
          {tool.subTags && (
            <span className={styles.cardSubTags}>
              {tool.subTags.join(" · ")}
            </span>
          )}
        </div>
      </div>
    </Link>
  );
}
