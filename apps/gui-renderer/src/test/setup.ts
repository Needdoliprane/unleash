// SPDX-License-Identifier: Apache-2.0
import "@testing-library/jest-dom/vitest";
import { cleanup, configure } from "@testing-library/react";
import { afterEach } from "vitest";

// Les espaces et diagnostics sont montés via React.lazy() : sous charge CI
// parallèle, la première importation dynamique peut dépasser 1000 ms.
configure({ asyncUtilTimeout: 5_000 });

afterEach(() => {
  cleanup();
});

const proto = Element.prototype as { scrollIntoView?: () => void };
if (typeof proto.scrollIntoView !== "function") {
  proto.scrollIntoView = () => {};
}

const win = window as { matchMedia?: (query: string) => MediaQueryList };
if (typeof win.matchMedia !== "function") {
  Object.defineProperty(window, "matchMedia", {
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => {},
      removeListener: () => {},
      addEventListener: () => {},
      removeEventListener: () => {},
      dispatchEvent: () => false,
    }),
  });
}

if (typeof ResizeObserver === "undefined") {
  globalThis.ResizeObserver = class ResizeObserver {
    observe(): void {}
    unobserve(): void {}
    disconnect(): void {}
  };
}

if (typeof HTMLCanvasElement !== "undefined") {
  Object.defineProperty(HTMLCanvasElement.prototype, "getContext", {
    configurable: true,
    value: () => null,
  });
}
