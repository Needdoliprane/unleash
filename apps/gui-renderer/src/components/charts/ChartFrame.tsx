// SPDX-License-Identifier: Apache-2.0

import { useEffect, useRef, useState, type ReactNode } from "react";

export function ChartFrame({
  height,
  defaultWidth = 320,
  className,
  children,
}: {
  readonly height: number;
  readonly defaultWidth?: number;
  readonly className?: string;
  readonly children: (size: { readonly width: number; readonly height: number }) => ReactNode;
}) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [width, setWidth] = useState<number>(defaultWidth);

  useEffect(() => {
    const node = containerRef.current;
    if (!node) return;

    const measure = (): void => {
      const next = Math.floor(node.getBoundingClientRect().width || node.clientWidth);
      if (next > 40) {
        setWidth(next);
      }
    };

    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => {
      observer.disconnect();
    };
  }, []);

  return (
    <div
      ref={containerRef}
      className={className ? `ui-chart-canvas ${className}` : "ui-chart-canvas"}
      style={{ minHeight: `${String(height)}px` }}
    >
      {children({ width, height })}
    </div>
  );
}
