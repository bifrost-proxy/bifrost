import { forwardRef, useEffect, useImperativeHandle, useRef } from "react";
import { isMacDesktopShell } from "../../runtime";
import styles from "./index.module.css";

export type PrismAccent = "teal" | "blue" | "amber";

export interface PrismBackdropHandle {
  setPointerRatio: (nx: number, ny: number) => void;
  resetPointer: () => void;
  setAccent: (accent: PrismAccent) => void;
}

interface PrismBackdropCanvasProps {
  isDark: boolean;
}

const PHI = (1 + Math.sqrt(5)) / 2;

const RAW_ICO: [number, number, number][] = [
  [-1, PHI, 0],
  [1, PHI, 0],
  [-1, -PHI, 0],
  [1, -PHI, 0],
  [0, -1, PHI],
  [0, 1, PHI],
  [0, -1, -PHI],
  [0, 1, -PHI],
  [PHI, 0, -1],
  [PHI, 0, 1],
  [-PHI, 0, -1],
  [-PHI, 0, 1],
].map(([x, y, z]) => {
  const len = Math.hypot(x, y, z);
  return [x / len, y / len, z / len];
});

const ICO_EDGES: [number, number][] = [];
for (let i = 0; i < RAW_ICO.length; i += 1) {
  for (let j = i + 1; j < RAW_ICO.length; j += 1) {
    const d = Math.hypot(
      RAW_ICO[i][0] - RAW_ICO[j][0],
      RAW_ICO[i][1] - RAW_ICO[j][1],
      RAW_ICO[i][2] - RAW_ICO[j][2],
    );
    if (d < 1.15) ICO_EDGES.push([i, j]);
  }
}

const INNER_OCT: [number, number, number][] = [
  [0, 1, 0],
  [0, -1, 0],
  [1, 0, 0],
  [-1, 0, 0],
  [0, 0, 1],
  [0, 0, -1],
];

const OCT_EDGES: [number, number][] = [
  [0, 2],
  [0, 3],
  [0, 4],
  [0, 5],
  [1, 2],
  [1, 3],
  [1, 4],
  [1, 5],
  [2, 4],
  [4, 3],
  [3, 5],
  [5, 2],
];

function prefersReducedMotion(): boolean {
  if (typeof window === "undefined" || !window.matchMedia) return false;
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

function rotate3D(
  x: number,
  y: number,
  z: number,
  rx: number,
  ry: number,
): [number, number, number] {
  const cy = Math.cos(ry);
  const sy = Math.sin(ry);
  const x1 = x * cy - z * sy;
  const z1 = x * sy + z * cy;
  const cx = Math.cos(rx);
  const sx = Math.sin(rx);
  const y2 = y * cx - z1 * sx;
  const z2 = y * sx + z1 * cx;
  return [x1, y2, z2];
}

function project(
  x: number,
  y: number,
  z: number,
  cx: number,
  cy: number,
  scale: number,
) {
  const fov = 5.4;
  const depth = fov / Math.max(1.2, fov - z);
  return {
    x: cx + x * scale * depth,
    y: cy + y * scale * depth,
    depth,
    z,
  };
}

/**
 * Architectural 3D Bifrost Prism & Spectral Refraction backdrop
 * inspired directly by https://bifrost-proxy.github.io (zero particles/stardust).
 */
const PrismBackdropCanvas = forwardRef<
  PrismBackdropHandle,
  PrismBackdropCanvasProps
>(function PrismBackdropCanvas({ isDark }, ref) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const isDarkRef = useRef(isDark);
  const reducedMotionRef = useRef(prefersReducedMotion());
  const targetYawRef = useRef(0);
  const targetPitchRef = useRef(0);
  const accentRef = useRef<PrismAccent>("teal");
  const pulseRef = useRef(0);
  const redrawStaticRef = useRef<(() => void) | null>(null);

  useEffect(() => {
    isDarkRef.current = isDark;
    pulseRef.current = 0.7;
    if (reducedMotionRef.current) {
      redrawStaticRef.current?.();
    }
  }, [isDark]);

  useImperativeHandle(
    ref,
    () => ({
      setPointerRatio(nx: number, ny: number) {
        targetYawRef.current = (nx - 0.5) * 1.1;
        targetPitchRef.current = (ny - 0.5) * 0.75;
      },
      resetPointer() {
        targetYawRef.current = 0;
        targetPitchRef.current = 0;
      },
      setAccent(accent: PrismAccent) {
        if (accentRef.current !== accent) {
          accentRef.current = accent;
          pulseRef.current = 0.85;
          if (reducedMotionRef.current) {
            redrawStaticRef.current?.();
          }
        }
      },
    }),
    [],
  );

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    let rafId: number | null = null;
    let width = 0;
    let height = 0;
    let camYaw = 0;
    let camPitch = 0;

    const resize = () => {
      const parent = canvas.parentElement;
      if (!parent) return;
      const rect = parent.getBoundingClientRect();
      width = Math.max(1, Math.floor(rect.width));
      height = Math.max(1, Math.floor(rect.height));
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      canvas.width = Math.round(width * dpr);
      canvas.height = Math.round(height * dpr);
      canvas.style.width = `${width}px`;
      canvas.style.height = `${height}px`;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    };

    const getPalette = () =>
      isDarkRef.current
        ? {
            teal: "rgba(46, 230, 200,",
            blue: "rgba(94, 162, 255,",
            amber: "rgba(243, 161, 84,",
            wire: "rgba(220, 245, 238,",
            glowAlpha: 0.24,
            gridAlpha: 0.1,
            ringAlpha: 0.3,
            beamAlpha: 0.28,
            prismScale: 0.85,
          }
        : {
            teal: "rgba(19, 165, 143,",
            blue: "rgba(53, 120, 229,",
            amber: "rgba(213, 121, 38,",
            wire: "rgba(17, 24, 22,",
            glowAlpha: 0.16,
            gridAlpha: 0.08,
            ringAlpha: 0.25,
            beamAlpha: 0.24,
            prismScale: 0.72,
          };

    const renderFrame = (timeMs: number, animate: boolean) => {
      const t = animate ? timeMs * 0.001 : 1.15;
      if (animate) {
        camYaw += (targetYawRef.current - camYaw) * 0.055;
        camPitch += (targetPitchRef.current - camPitch) * 0.055;
        pulseRef.current *= 0.94;
      } else {
        camYaw = 0;
        camPitch = 0;
        pulseRef.current = 0;
      }

      ctx.clearRect(0, 0, width, height);
      const pal = getPalette();
      const cx = width > 960 ? width * 0.74 : width * 0.56;
      const cy = width > 960 ? height * 0.42 : height * 0.32;
      const scale = Math.min(width, height) * (width > 960 ? 0.23 : 0.2);
      const baseRx = 0.26 + camPitch * 0.32 + Math.sin(t * 0.4) * 0.07;
      const baseRy = t * 0.26 + camYaw * 0.5;

      // 1. Ambient spectral radial halo behind the 3D prism
      const accentColor =
        accentRef.current === "blue"
          ? pal.blue
          : accentRef.current === "amber"
            ? pal.amber
            : pal.teal;
      const halo = ctx.createRadialGradient(
        cx,
        cy,
        scale * 0.08,
        cx,
        cy,
        scale * 2.8,
      );
      halo.addColorStop(
        0,
        `${accentColor}${(pal.glowAlpha + pulseRef.current * 0.12).toFixed(3)})`,
      );
      halo.addColorStop(
        0.52,
        `${pal.blue}${(pal.glowAlpha * 0.36).toFixed(3)})`,
      );
      halo.addColorStop(1, "rgba(0,0,0,0)");
      ctx.fillStyle = halo;
      ctx.fillRect(0, 0, width, height);

      // 2. Tilted 3D perspective floor grid (horizon lines)
      ctx.lineWidth = 1;
      ctx.strokeStyle = `${pal.teal}${pal.gridAlpha})`;
      const gridY = 1.95;
      const gridRx = 0.26 + camPitch * 0.12;
      const gridRy = camYaw * 0.18;
      for (let g = -6; g <= 6; g += 1) {
        const a = project(
          ...rotate3D(g * 0.72, gridY, -3.4, gridRx, gridRy),
          cx,
          cy,
          scale,
        );
        const b = project(
          ...rotate3D(g * 0.72, gridY, 2.4, gridRx, gridRy),
          cx,
          cy,
          scale,
        );
        ctx.beginPath();
        ctx.moveTo(a.x, a.y);
        ctx.lineTo(b.x, b.y);
        ctx.stroke();
      }
      for (let gz = -4; gz <= 3; gz += 1) {
        const a = project(
          ...rotate3D(-4.3, gridY, gz * 0.72, gridRx, gridRy),
          cx,
          cy,
          scale,
        );
        const b = project(
          ...rotate3D(4.3, gridY, gz * 0.72, gridRx, gridRy),
          cx,
          cy,
          scale,
        );
        ctx.beginPath();
        ctx.moveTo(a.x, a.y);
        ctx.lineTo(b.x, b.y);
        ctx.stroke();
      }

      // 3. Sweeping 3D gyroscopic orbital rings
      const drawRing = (
        radius: number,
        tiltX: number,
        tiltZ: number,
        spin: number,
        colorStr: string,
        dash: boolean,
      ) => {
        ctx.save();
        if (dash) ctx.setLineDash([4, 6]);
        ctx.beginPath();
        const segs = 72;
        for (let s = 0; s <= segs; s += 1) {
          const a = (s / segs) * Math.PI * 2 + spin;
          const x = Math.cos(a) * radius;
          const y = Math.sin(a) * radius * Math.cos(tiltX);
          const z = Math.sin(a) * radius * Math.sin(tiltX);
          const cz = Math.cos(tiltZ);
          const sz = Math.sin(tiltZ);
          const rx = x * cz - y * sz;
          const ry = x * sz + y * cz;
          const p = project(
            ...rotate3D(rx, ry, z, baseRx * 0.58, camYaw * 0.32),
            cx,
            cy,
            scale,
          );
          if (s === 0) ctx.moveTo(p.x, p.y);
          else ctx.lineTo(p.x, p.y);
        }
        ctx.strokeStyle = colorStr;
        ctx.lineWidth = 1.15;
        ctx.stroke();
        ctx.restore();
      };

      drawRing(
        1.78,
        1.14,
        0.34,
        t * 0.18,
        `${pal.teal}${pal.ringAlpha})`,
        false,
      );
      drawRing(
        2.16,
        -1.04,
        -0.4,
        -t * 0.13,
        `${pal.blue}${(pal.ringAlpha * 0.85).toFixed(3)})`,
        true,
      );

      // 4. Clean 3D spectral refraction light beams (incoming -> Teal / Blue / Amber arcs)
      const lanes = [
        { yOut: -0.78, zOut: 0.45, color: pal.teal },
        { yOut: 0.04, zOut: -0.25, color: pal.blue },
        { yOut: 0.84, zOut: 0.35, color: pal.amber },
      ];
      for (let li = 0; li < lanes.length; li += 1) {
        const lane = lanes[li];
        const pIn = project(
          ...rotate3D(-4.2, (li - 1) * 0.13, 0.1, baseRx * 0.38, camYaw * 0.22),
          cx,
          cy,
          scale,
        );
        const pMid = project(0, 0, 0, cx, cy, scale);
        const pOut = project(
          ...rotate3D(3.6, lane.yOut, lane.zOut, baseRx * 0.38, camYaw * 0.22),
          cx,
          cy,
          scale,
        );

        ctx.beginPath();
        ctx.moveTo(pIn.x, pIn.y);
        ctx.quadraticCurveTo((pIn.x + pMid.x) * 0.5, pIn.y, pMid.x, pMid.y);
        ctx.strokeStyle = `${pal.wire}0.10)`;
        ctx.lineWidth = 1.1;
        ctx.stroke();

        ctx.beginPath();
        ctx.moveTo(pMid.x, pMid.y);
        ctx.quadraticCurveTo((pMid.x + pOut.x) * 0.5, pOut.y, pOut.x, pOut.y);
        ctx.strokeStyle = `${lane.color}${pal.beamAlpha})`;
        ctx.lineWidth = 1.45;
        ctx.stroke();
      }

      // 5. Outer 3D Icosahedral Bifrost Prism wireframe (crisp geometric edges only)
      const pulseScale = 1 + pulseRef.current * 0.07;
      const projIco = RAW_ICO.map(([x, y, z]) =>
        project(
          ...rotate3D(
            x * pulseScale,
            y * pulseScale,
            z * pulseScale,
            baseRx,
            baseRy,
          ),
          cx,
          cy,
          scale,
        ),
      );
      for (const [a, b] of ICO_EDGES) {
        const pa = projIco[a];
        const pb = projIco[b];
        const avgDepth = (pa.depth + pb.depth) * 0.5;
        const alpha =
          Math.max(0.12, Math.min(0.68, (avgDepth - 0.72) * 1.3)) *
          pal.prismScale;
        ctx.beginPath();
        ctx.moveTo(pa.x, pa.y);
        ctx.lineTo(pb.x, pb.y);
        ctx.strokeStyle = `${accentColor}${alpha.toFixed(3)})`;
        ctx.lineWidth = avgDepth > 1 ? 1.4 : 0.85;
        ctx.stroke();
      }

      // 6. Inner counter-rotating Octahedral Amber Core wireframe
      const projOct = INNER_OCT.map(([x, y, z]) =>
        project(
          ...rotate3D(
            x * 0.54,
            y * 0.54,
            z * 0.54,
            -baseRx * 1.25,
            -baseRy * 1.4,
          ),
          cx,
          cy,
          scale,
        ),
      );
      for (const [a, b] of OCT_EDGES) {
        ctx.beginPath();
        ctx.moveTo(projOct[a].x, projOct[a].y);
        ctx.lineTo(projOct[b].x, projOct[b].y);
        ctx.strokeStyle = `${pal.amber}${(0.52 * pal.prismScale).toFixed(3)})`;
        ctx.lineWidth = 1.15;
        ctx.stroke();
      }
    };

    const stopLoop = () => {
      if (rafId !== null) {
        window.cancelAnimationFrame(rafId);
        rafId = null;
      }
    };

    // Keep the full-window Retina canvas from redrawing at ProMotion rates.
    const minInterval = isMacDesktopShell() ? 1000 / 30 - 1 : 0;
    let lastFrame = -Infinity;
    const tick = (now: number) => {
      if (document.hidden || reducedMotionRef.current) {
        stopLoop();
        return;
      }
      if (now - lastFrame >= minInterval) {
        lastFrame = now;
        renderFrame(now, true);
      }
      rafId = window.requestAnimationFrame(tick);
    };

    const startLoop = () => {
      if (reducedMotionRef.current) {
        stopLoop();
        renderFrame(0, false);
        return;
      }
      if (!document.hidden && rafId === null) {
        rafId = window.requestAnimationFrame(tick);
      }
    };

    resize();
    redrawStaticRef.current = () => renderFrame(0, false);
    startLoop();

    const resizeObserver =
      typeof ResizeObserver !== "undefined"
        ? new ResizeObserver(() => {
            resize();
            if (reducedMotionRef.current) {
              renderFrame(0, false);
            }
          })
        : null;
    if (resizeObserver && canvas.parentElement) {
      resizeObserver.observe(canvas.parentElement);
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
      startLoop();
    };
    motionMedia?.addEventListener?.("change", handleMotionChange);

    return () => {
      stopLoop();
      redrawStaticRef.current = null;
      resizeObserver?.disconnect();
      document.removeEventListener("visibilitychange", handleVisibilityChange);
      motionMedia?.removeEventListener?.("change", handleMotionChange);
    };
  }, []);

  return (
    <canvas
      ref={canvasRef}
      className={styles.prismCanvas}
      aria-hidden="true"
      data-testid="toolbox-prism-canvas"
    />
  );
});

export default PrismBackdropCanvas;
