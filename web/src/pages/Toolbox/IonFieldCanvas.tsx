import {
  forwardRef,
  useEffect,
  useImperativeHandle,
  useRef,
} from "react";
import type { ToolboxAccent } from "./toolboxData";
import styles from "./index.module.css";

export interface IonFieldHandle {
  setPointer: (clientX: number, clientY: number) => void;
  clearPointer: () => void;
  emitHoverBurst: (
    clientX: number,
    clientY: number,
    accent: ToolboxAccent,
    count?: number,
  ) => void;
  emitCardEdgeIons: (rect: DOMRect, accent: ToolboxAccent, count?: number) => void;
}

interface IonFieldCanvasProps {
  isDark: boolean;
}

interface AmbientIon {
  x: number;
  y: number;
  vx: number;
  vy: number;
  radius: number;
  alpha: number;
  phase: number;
  speed: number;
  colorIndex: number;
}

interface HoverIon {
  x: number;
  y: number;
  vx: number;
  vy: number;
  radius: number;
  life: number;
  maxLife: number;
  accent: ToolboxAccent;
  streak: boolean;
  twinklePhase: number;
}

interface AccentPalette {
  core: string;
  glow: string;
  rgb: [number, number, number];
}

const DARK_PALETTES: Record<ToolboxAccent, AccentPalette> = {
  cyan: { core: "#e0f7ff", glow: "#22d3ee", rgb: [34, 211, 238] },
  blue: { core: "#dbeafe", glow: "#38bdf8", rgb: [56, 189, 248] },
  teal: { core: "#ccfbf1", glow: "#2dd4bf", rgb: [45, 212, 191] },
  sky: { core: "#e0f2fe", glow: "#60a5fa", rgb: [96, 165, 250] },
  emerald: { core: "#d1fae5", glow: "#34d399", rgb: [52, 211, 153] },
};

const LIGHT_PALETTES: Record<ToolboxAccent, AccentPalette> = {
  cyan: { core: "#ffffff", glow: "#06b6d4", rgb: [6, 182, 212] },
  blue: { core: "#ffffff", glow: "#3b82f6", rgb: [59, 130, 246] },
  teal: { core: "#ffffff", glow: "#14b8a6", rgb: [20, 184, 166] },
  sky: { core: "#ffffff", glow: "#0ea5e9", rgb: [14, 165, 233] },
  emerald: { core: "#ffffff", glow: "#10b981", rgb: [16, 185, 129] },
};

const AMBIENT_COLORS_DARK: [number, number, number][] = [
  [45, 212, 191],
  [56, 189, 248],
  [96, 165, 250],
];

const AMBIENT_COLORS_LIGHT: [number, number, number][] = [
  [13, 148, 136],
  [14, 165, 233],
  [53, 120, 229],
];

const MAX_HOVER_IONS = 160;
const LINK_DISTANCE = 118;
const POINTER_RADIUS = 165;

function prefersReducedMotion(): boolean {
  if (typeof window === "undefined" || !window.matchMedia) return false;
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

function createAmbientIons(width: number, height: number): AmbientIon[] {
  const area = Math.max(1, width * height);
  const count = Math.max(24, Math.min(58, Math.round(area / 22000)));
  const ions: AmbientIon[] = [];
  for (let i = 0; i < count; i += 1) {
    ions.push({
      x: Math.random() * width,
      y: Math.random() * height,
      vx: (Math.random() - 0.5) * 0.28,
      vy: (Math.random() - 0.5) * 0.24 - 0.05,
      radius: 1.1 + Math.random() * 1.9,
      alpha: 0.28 + Math.random() * 0.45,
      phase: Math.random() * Math.PI * 2,
      speed: 0.012 + Math.random() * 0.02,
      colorIndex: i % 3,
    });
  }
  return ions;
}

const IonFieldCanvas = forwardRef<IonFieldHandle, IonFieldCanvasProps>(
  function IonFieldCanvas({ isDark }, ref) {
    const bgCanvasRef = useRef<HTMLCanvasElement | null>(null);
    const fgCanvasRef = useRef<HTMLCanvasElement | null>(null);
    const isDarkRef = useRef(isDark);
    const reducedMotionRef = useRef(prefersReducedMotion());
    const pointerRef = useRef<{ x: number; y: number; active: boolean }>({
      x: 0,
      y: 0,
      active: false,
    });
    const hoverIonsRef = useRef<HoverIon[]>([]);
    const sizeRef = useRef({ width: 0, height: 0, dpr: 1 });
    const redrawStaticRef = useRef<(() => void) | null>(null);

    useEffect(() => {
      isDarkRef.current = isDark;
      if (reducedMotionRef.current) {
        redrawStaticRef.current?.();
      }
    }, [isDark]);

    useImperativeHandle(
      ref,
      () => ({
        setPointer(clientX: number, clientY: number) {
          const canvas = bgCanvasRef.current;
          if (!canvas) return;
          const rect = canvas.getBoundingClientRect();
          pointerRef.current = {
            x: clientX - rect.left,
            y: clientY - rect.top,
            active: true,
          };
        },
        clearPointer() {
          pointerRef.current.active = false;
        },
        emitHoverBurst(
          clientX: number,
          clientY: number,
          accent: ToolboxAccent,
          count = 4,
        ) {
          if (reducedMotionRef.current) return;
          const canvas = fgCanvasRef.current;
          if (!canvas) return;
          const rect = canvas.getBoundingClientRect();
          const originX = clientX - rect.left;
          const originY = clientY - rect.top;
          const pool = hoverIonsRef.current;

          for (let i = 0; i < count; i += 1) {
            if (pool.length >= MAX_HOVER_IONS) {
              pool.shift();
            }
            const angle = Math.random() * Math.PI * 2;
            const speed = 0.55 + Math.random() * 1.9;
            pool.push({
              x: originX + (Math.random() - 0.5) * 14,
              y: originY + (Math.random() - 0.5) * 14,
              vx: Math.cos(angle) * speed,
              vy: Math.sin(angle) * speed - 0.45,
              radius: 1.4 + Math.random() * 2.2,
              life: 0,
              maxLife: 34 + Math.random() * 32,
              accent,
              streak: Math.random() < 0.35,
              twinklePhase: Math.random() * Math.PI * 2,
            });
          }
        },
        emitCardEdgeIons(rect: DOMRect, accent: ToolboxAccent, count = 12) {
          if (reducedMotionRef.current) return;
          const canvas = fgCanvasRef.current;
          if (!canvas) return;
          const canvasRect = canvas.getBoundingClientRect();
          const left = rect.left - canvasRect.left;
          const top = rect.top - canvasRect.top;
          const pool = hoverIonsRef.current;

          for (let i = 0; i < count; i += 1) {
            if (pool.length >= MAX_HOVER_IONS) {
              pool.shift();
            }
            const edge = i % 4;
            let x = left;
            let y = top;
            let vx = 0;
            let vy = 0;
            if (edge === 0) {
              x = left + Math.random() * rect.width;
              y = top;
              vx = (Math.random() - 0.5) * 0.9;
              vy = -(0.5 + Math.random() * 1.1);
            } else if (edge === 1) {
              x = left + rect.width;
              y = top + Math.random() * rect.height;
              vx = 0.5 + Math.random() * 1.1;
              vy = (Math.random() - 0.5) * 0.9 - 0.25;
            } else if (edge === 2) {
              x = left + Math.random() * rect.width;
              y = top + rect.height;
              vx = (Math.random() - 0.5) * 0.9;
              vy = 0.35 + Math.random() * 0.8;
            } else {
              x = left;
              y = top + Math.random() * rect.height;
              vx = -(0.5 + Math.random() * 1.1);
              vy = (Math.random() - 0.5) * 0.9 - 0.25;
            }
            pool.push({
              x,
              y,
              vx,
              vy,
              radius: 1.5 + Math.random() * 2.1,
              life: 0,
              maxLife: 38 + Math.random() * 34,
              accent,
              streak: Math.random() < 0.42,
              twinklePhase: Math.random() * Math.PI * 2,
            });
          }
        },
      }),
      [],
    );

    useEffect(() => {
      const bgCanvas = bgCanvasRef.current;
      const fgCanvas = fgCanvasRef.current;
      if (!bgCanvas || !fgCanvas) return;
      const bgCtx = bgCanvas.getContext("2d");
      const fgCtx = fgCanvas.getContext("2d");
      if (!bgCtx || !fgCtx) return;

      let rafId: number | null = null;
      let ambientIons: AmbientIon[] = [];

      const resize = () => {
        const parent = bgCanvas.parentElement;
        if (!parent) return;
        const rect = parent.getBoundingClientRect();
        const width = Math.max(1, Math.floor(rect.width));
        const height = Math.max(1, Math.floor(rect.height));
        const dpr = Math.min(window.devicePixelRatio || 1, 2);

        sizeRef.current = { width, height, dpr };

        for (const canvas of [bgCanvas, fgCanvas]) {
          canvas.width = Math.floor(width * dpr);
          canvas.height = Math.floor(height * dpr);
          canvas.style.width = `${width}px`;
          canvas.style.height = `${height}px`;
        }
        bgCtx.setTransform(dpr, 0, 0, dpr, 0, 0);
        fgCtx.setTransform(dpr, 0, 0, dpr, 0, 0);

        ambientIons = createAmbientIons(width, height);
      };

      const drawAmbient = (animate: boolean) => {
        const { width, height } = sizeRef.current;
        const dark = isDarkRef.current;
        const colors = dark ? AMBIENT_COLORS_DARK : AMBIENT_COLORS_LIGHT;
        const pointer = pointerRef.current;

        bgCtx.clearRect(0, 0, width, height);

        // Update positions & draw ambient ion stardust
        for (let i = 0; i < ambientIons.length; i += 1) {
          const ion = ambientIons[i];
          if (animate) {
            ion.phase += ion.speed;
            ion.x += ion.vx + Math.sin(ion.phase) * 0.12;
            ion.y += ion.vy + Math.cos(ion.phase * 0.8) * 0.08;

            if (pointer.active) {
              const dx = ion.x - pointer.x;
              const dy = ion.y - pointer.y;
              const distSq = dx * dx + dy * dy;
              if (distSq > 4 && distSq < POINTER_RADIUS * POINTER_RADIUS) {
                const dist = Math.sqrt(distSq);
                const push = (1 - dist / POINTER_RADIUS) * 0.18;
                ion.x += (dx / dist) * push;
                ion.y += (dy / dist) * push;
              }
            }

            if (ion.x < -20) ion.x = width + 20;
            else if (ion.x > width + 20) ion.x = -20;
            if (ion.y < -20) ion.y = height + 20;
            else if (ion.y > height + 20) ion.y = -20;
          }

          const twinkle = 0.65 + 0.35 * Math.sin(ion.phase);
          const alpha = ion.alpha * twinkle * (dark ? 0.95 : 0.72);
          const [r, g, b] = colors[ion.colorIndex];

          // Soft radial aura
          const auraRadius = ion.radius * (dark ? 4.2 : 3.4);
          const grad = bgCtx.createRadialGradient(
            ion.x,
            ion.y,
            0,
            ion.x,
            ion.y,
            auraRadius,
          );
          grad.addColorStop(0, `rgba(${r}, ${g}, ${b}, ${alpha * 0.6})`);
          grad.addColorStop(1, `rgba(${r}, ${g}, ${b}, 0)`);
          bgCtx.fillStyle = grad;
          bgCtx.beginPath();
          bgCtx.arc(ion.x, ion.y, auraRadius, 0, Math.PI * 2);
          bgCtx.fill();

          // Bright pinpoint ion nucleus
          bgCtx.fillStyle = dark
            ? `rgba(224, 247, 255, ${Math.min(1, alpha * 1.15)})`
            : `rgba(${r}, ${g}, ${b}, ${Math.min(0.95, alpha * 1.25)})`;
          bgCtx.beginPath();
          bgCtx.arc(ion.x, ion.y, ion.radius * 0.68, 0, Math.PI * 2);
          bgCtx.fill();
        }

        // Subtle constellation filaments between nearby ions
        bgCtx.lineWidth = 0.75;
        for (let i = 0; i < ambientIons.length; i += 1) {
          const a = ambientIons[i];
          for (let j = i + 1; j < ambientIons.length; j += 1) {
            const b = ambientIons[j];
            const dx = a.x - b.x;
            const dy = a.y - b.y;
            const distSq = dx * dx + dy * dy;
            if (distSq < LINK_DISTANCE * LINK_DISTANCE) {
              const ratio = 1 - Math.sqrt(distSq) / LINK_DISTANCE;
              const lineAlpha = ratio * (dark ? 0.14 : 0.1);
              bgCtx.strokeStyle = dark
                ? `rgba(56, 189, 248, ${lineAlpha})`
                : `rgba(19, 165, 143, ${lineAlpha})`;
              bgCtx.beginPath();
              bgCtx.moveTo(a.x, a.y);
              bgCtx.lineTo(b.x, b.y);
              bgCtx.stroke();
            }
          }

          if (animate && pointer.active) {
            const dx = a.x - pointer.x;
            const dy = a.y - pointer.y;
            const distSq = dx * dx + dy * dy;
            if (distSq < POINTER_RADIUS * POINTER_RADIUS) {
              const ratio = 1 - Math.sqrt(distSq) / POINTER_RADIUS;
              bgCtx.strokeStyle = dark
                ? `rgba(45, 212, 191, ${ratio * 0.28})`
                : `rgba(2, 132, 199, ${ratio * 0.22})`;
              bgCtx.beginPath();
              bgCtx.moveTo(a.x, a.y);
              bgCtx.lineTo(pointer.x, pointer.y);
              bgCtx.stroke();
            }
          }
        }
      };

      const drawHoverIons = () => {
        const { width, height } = sizeRef.current;
        const dark = isDarkRef.current;
        const palettes = dark ? DARK_PALETTES : LIGHT_PALETTES;
        const pool = hoverIonsRef.current;

        fgCtx.clearRect(0, 0, width, height);
        if (pool.length === 0) return;

        for (let i = pool.length - 1; i >= 0; i -= 1) {
          const p = pool[i];
          p.life += 1;
          if (p.life >= p.maxLife) {
            pool.splice(i, 1);
            continue;
          }

          // Smooth aerodynamic drag + upward ion drift + gentle swirl
          const progress = p.life / p.maxLife;
          p.vx *= 0.965;
          p.vy = p.vy * 0.965 - 0.018;
          p.x += p.vx + Math.sin(p.life * 0.16 + p.twinklePhase) * 0.16;
          p.y += p.vy;

          const fadeIn = Math.min(1, p.life / 5);
          const fadeOut = 1 - progress * progress;
          const twinkle = 0.78 + 0.22 * Math.sin(p.life * 0.35 + p.twinklePhase);
          const alpha = fadeIn * fadeOut * twinkle;
          const palette = palettes[p.accent];
          const [r, g, b] = palette.rgb;

          // Luminous radial glow
          const glowRadius = p.radius * (dark ? 5.0 : 3.6);
          const grad = fgCtx.createRadialGradient(
            p.x,
            p.y,
            0,
            p.x,
            p.y,
            glowRadius,
          );
          grad.addColorStop(
            0,
            `rgba(${r}, ${g}, ${b}, ${alpha * (dark ? 0.85 : 0.72)})`,
          );
          grad.addColorStop(
            0.48,
            `rgba(${r}, ${g}, ${b}, ${alpha * (dark ? 0.3 : 0.22)})`,
          );
          grad.addColorStop(1, `rgba(${r}, ${g}, ${b}, 0)`);
          fgCtx.fillStyle = grad;
          fgCtx.beginPath();
          fgCtx.arc(p.x, p.y, glowRadius, 0, Math.PI * 2);
          fgCtx.fill();

          // Optional ion velocity streak
          if (p.streak) {
            fgCtx.strokeStyle = `rgba(${r}, ${g}, ${b}, ${alpha * (dark ? 0.55 : 0.42)})`;
            fgCtx.lineWidth = Math.max(0.8, p.radius * 0.42);
            fgCtx.beginPath();
            fgCtx.moveTo(p.x, p.y);
            fgCtx.lineTo(p.x - p.vx * 3.4, p.y - p.vy * 3.4);
            fgCtx.stroke();
          }

          // Crisp bright ion core
          fgCtx.fillStyle = dark
            ? `rgba(240, 253, 255, ${alpha})`
            : `rgba(255, 255, 255, ${Math.min(0.95, alpha * 1.1)})`;
          fgCtx.beginPath();
          fgCtx.arc(p.x, p.y, p.radius * (dark ? 0.56 : 0.48), 0, Math.PI * 2);
          fgCtx.fill();
        }
      };

      const stopLoop = () => {
        if (rafId !== null) {
          window.cancelAnimationFrame(rafId);
          rafId = null;
        }
      };

      const tick = () => {
        if (document.hidden || reducedMotionRef.current) {
          stopLoop();
          return;
        }
        drawAmbient(true);
        drawHoverIons();
        rafId = window.requestAnimationFrame(tick);
      };

      const startLoop = () => {
        if (reducedMotionRef.current) {
          stopLoop();
          drawAmbient(false);
          fgCtx.clearRect(0, 0, sizeRef.current.width, sizeRef.current.height);
          return;
        }
        if (!document.hidden && rafId === null) {
          rafId = window.requestAnimationFrame(tick);
        }
      };

      resize();
      redrawStaticRef.current = () => drawAmbient(false);
      startLoop();

      const resizeObserver =
        typeof ResizeObserver !== "undefined"
          ? new ResizeObserver(() => {
              resize();
              if (reducedMotionRef.current) {
                drawAmbient(false);
              }
            })
          : null;
      if (resizeObserver && bgCanvas.parentElement) {
        resizeObserver.observe(bgCanvas.parentElement);
      }

      const handleVisibilityChange = () => {
        if (document.hidden) {
          stopLoop();
        } else {
          startLoop();
        }
      };
      document.addEventListener("visibilitychange", handleVisibilityChange);

      const motionMedia = window.matchMedia?.("(prefers-reduced-motion: reduce)");
      const handleMotionChange = (event: MediaQueryListEvent) => {
        reducedMotionRef.current = event.matches;
        if (event.matches) {
          hoverIonsRef.current = [];
        }
        startLoop();
      };
      motionMedia?.addEventListener?.("change", handleMotionChange);

      return () => {
        stopLoop();
        redrawStaticRef.current = null;
        resizeObserver?.disconnect();
        document.removeEventListener("visibilitychange", handleVisibilityChange);
        motionMedia?.removeEventListener?.("change", handleMotionChange);
        hoverIonsRef.current = [];
      };
    }, []);

    return (
      <>
        <canvas
          ref={bgCanvasRef}
          className={styles.bgCanvas}
          aria-hidden="true"
          data-testid="toolbox-ion-bg-canvas"
        />
        <canvas
          ref={fgCanvasRef}
          className={styles.fgCanvas}
          aria-hidden="true"
          data-testid="toolbox-ion-fg-canvas"
        />
      </>
    );
  },
);

export default IonFieldCanvas;
