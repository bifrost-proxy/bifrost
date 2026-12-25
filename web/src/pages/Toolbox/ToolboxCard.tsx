import { useRef, type PointerEvent, type ReactNode } from "react";
import { Link } from "react-router-dom";
import { ArrowRightOutlined } from "@ant-design/icons";
import type { ToolboxAccent, ToolboxToolItem } from "./toolboxData";
import { useI18n } from "../../i18n";
import styles from "./index.module.css";

interface ToolboxCardProps {
  tool: ToolboxToolItem;
  icon: ReactNode;
  onAccentHover: (accent: ToolboxAccent) => void;
}

const MAX_TILT_DEG = 3.2;

export default function ToolboxCard({
  tool,
  icon,
  onAccentHover,
}: ToolboxCardProps) {
  const { t } = useI18n();
  const cardRef = useRef<HTMLAnchorElement | null>(null);
  const title = t(tool.titleKey);
  const description = t(tool.descriptionKey);

  const updatePointerEffect = (clientX: number, clientY: number) => {
    const el = cardRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;

    const localX = clientX - rect.left;
    const localY = clientY - rect.top;
    const px = Math.max(0, Math.min(1, localX / rect.width));
    const py = Math.max(0, Math.min(1, localY / rect.height));

    el.style.setProperty("--sx", `${localX.toFixed(1)}px`);
    el.style.setProperty("--sy", `${localY.toFixed(1)}px`);
    el.style.setProperty("--rx", `${((0.5 - py) * MAX_TILT_DEG * 2).toFixed(2)}deg`);
    el.style.setProperty("--ry", `${((px - 0.5) * MAX_TILT_DEG * 2).toFixed(2)}deg`);
  };

  const handlePointerEnter = (event: PointerEvent<HTMLAnchorElement>) => {
    const el = cardRef.current;
    if (!el) return;
    updatePointerEffect(event.clientX, event.clientY);
    el.dataset.hovered = "true";
    onAccentHover(tool.accent);
  };

  const handlePointerMove = (event: PointerEvent<HTMLAnchorElement>) => {
    updatePointerEffect(event.clientX, event.clientY);
  };

  const handlePointerLeave = () => {
    const el = cardRef.current;
    if (!el) return;
    delete el.dataset.hovered;
    el.style.setProperty("--rx", "0deg");
    el.style.setProperty("--ry", "0deg");
  };

  return (
    <div className={styles.cardSlot}>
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
        onFocus={() => onAccentHover(tool.accent)}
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
    </div>
  );
}
