// SPDX-License-Identifier: Apache-2.0

import { act, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ITerminalInitOnlyOptions, ITerminalOptions } from "@xterm/xterm";
import { TerminalPanel } from "../components/TerminalPanel";
import { FixtureTransport } from "../test/fixtureTransport";
import type { TerminalProjection } from "../ipc/types";

const mock = vi.hoisted(() => ({
  instances: [] as {
    textarea: HTMLTextAreaElement;
    options: ITerminalOptions;
    cols: number;
    rows: number;
    dispose: ReturnType<typeof vi.fn>;
    resize: ReturnType<typeof vi.fn>;
    buffer: { active: { viewportY: number; baseY: number } };
    scrollToLine: ReturnType<typeof vi.fn>;
  }[],
  deferWrites: false,
  fontSize: "15px",
  width: 252,
  resize: () => {},
}));

vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    options: ITerminalOptions;
    cols: number;
    rows: number;
    element: HTMLElement | undefined;
    textarea = document.createElement("textarea");
    dispose = vi.fn();
    buffer = { active: { viewportY: 0, baseY: 0 } };
    scrollToLine = vi.fn();
    scrollToBottom = vi.fn();
    writeln = vi.fn((_line: string, callback?: () => void) => {
      if (!mock.deferWrites) callback?.();
    });
    resize = vi.fn((cols: number, rows: number) => {
      this.cols = cols;
      this.rows = rows;
    });
    constructor(options: ITerminalOptions & ITerminalInitOnlyOptions) {
      this.options = options;
      this.cols = options.cols ?? 80;
      this.rows = options.rows ?? 24;
      mock.instances.push(this);
    }
    open(host: HTMLElement) {
      this.element = document.createElement("div");
      const measure = document.createElement("span");
      measure.className = "xterm-char-measure-element";
      measure.textContent = "W".repeat(32);
      measure.getBoundingClientRect = () =>
        ({
          width: (this.options.fontSize ?? 15) * 0.6 * 32,
          height: this.options.fontSize,
        }) as DOMRect;
      this.element.append(measure, this.textarea);
      host.append(this.element);
    }
  },
}));

const terminal: TerminalProjection = {
  processRunUuid: "00000000-0000-4000-8000-000000000001",
  worktree: "atelier",
  leaseId: null,
  fence: 1,
  attached: true,
  initialLines: ["Glyphes lisibles à 200 %", "Été — fenêtre étroite"],
};

describe("F-01 / T-F014-010 — métriques du terminal", () => {
  beforeEach(() => {
    mock.instances.length = 0;
    mock.fontSize = "15px";
    mock.width = 252;
    const getComputedStyle = window.getComputedStyle.bind(window);
    vi.spyOn(window, "getComputedStyle").mockImplementation((element) => {
      if (element.classList.contains("xterm-host")) {
        const style = getComputedStyle(element);
        style.fontSize = mock.fontSize;
        style.fontFamily = '"Courier New", monospace';
        style.lineHeight = String(parseFloat(mock.fontSize) * 1.4) + "px";
        style.paddingLeft = "8px";
        style.paddingRight = "8px";
        return style;
      }
      return getComputedStyle(element);
    });
    vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockImplementation(function (
      this: HTMLElement,
    ) {
      return this.classList.contains("xterm-host") ? mock.width : 0;
    });
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(callback: () => void) {
          mock.resize = callback;
        }
        observe() {}
        disconnect() {}
      },
    );
  });

  afterEach(() => {
    document.documentElement.removeAttribute("data-ui-scale");
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("ajuste les cellules et colonnes à 320 px lors du passage à 200 % et conserve le focus et la session serveur", async () => {
    const transport = new FixtureTransport({});
    render(<TerminalPanel terminal={terminal} transport={transport} />);
    const host = screen.getByRole("region", { name: "Vue émulateur terminal" });
    host.focus();
    expect(mock.instances).toHaveLength(1);
    const instance = mock.instances[0];
    if (!instance) throw new Error("xterm n’a pas été initialisé");
    expect(instance.options.fontSize).toBe(15);
    expect(instance.options.lineHeight).toBeCloseTo(1.4);
    expect(instance.cols).toBe(26);
    instance.buffer.active = { viewportY: 4, baseY: 20 };

    act(() => {
      document.documentElement.setAttribute("data-ui-scale", "200");
    });
    await waitFor(() => {
      expect(mock.instances.at(-1)?.options.fontSize).toBe(30);
    });
    expect(mock.instances.at(-1)?.cols).toBe(13);
    expect(13 * 18).toBeLessThanOrEqual(mock.width - 16);
    expect(instance.dispose).toHaveBeenCalledOnce();
    expect(mock.instances.at(-1)?.scrollToLine).toHaveBeenCalledWith(4);
    expect(transport.commands("AcquireTerminal")).toHaveLength(0);
    expect(transport.commands("StopProcess")).toHaveLength(0);
    expect(host).toHaveFocus();
    expect(screen.getByRole("region", { name: "Vue émulateur terminal" })).toHaveAttribute(
      "tabindex",
      "0",
    );
  });

  it("refait la mise en page sur redimensionnement avec la métrique de caractère observée", async () => {
    mock.fontSize = "30px";
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport({})} />);
    const instance = mock.instances[0];
    if (!instance) throw new Error("xterm n’a pas été initialisé");
    expect(instance.options.fontSize).toBe(30);
    expect(instance.cols).toBe(13);
    act(() => {
      mock.width = 180;
      mock.resize();
    });
    await waitFor(() => {
      expect(instance.cols).toBe(9);
    });
    expect(instance.cols * 18).toBeLessThanOrEqual(mock.width - 16);
  });

  it("réajuste aussi les cellules lorsque les frames d’animation sont suspendues", () => {
    vi.spyOn(window, "requestAnimationFrame").mockReturnValue(123);
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport({})} />);
    const instance = mock.instances[0];
    if (!instance) throw new Error("xterm n’a pas été initialisé");
    act(() => {
      mock.width = 180;
      mock.resize();
    });
    expect(instance.cols).toBe(18);
  });
});

it("exclut la saisie interne inactive xterm du parcours clavier", async () => {
  render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
  await waitFor(() => {
    expect(mock.instances.at(-1)?.textarea.tabIndex).toBe(-1);
  });
});

it("préserve le suivi du bas si une lecture remplace un replay encore en cours", async () => {
  mock.deferWrites = false;
  const { rerender } = render(
    <TerminalPanel terminal={terminal} transport={new FixtureTransport()} />,
  );
  mock.deferWrites = true;
  rerender(
    <TerminalPanel
      terminal={{ ...terminal, initialLines: ["nouvelle sortie"] }}
      transport={new FixtureTransport()}
    />,
  );
  const pending = mock.instances.at(-1);
  if (!pending) throw new Error("Émulateur en attente absent");
  pending.buffer.active.baseY = 100;
  pending.buffer.active.viewportY = 0;
  mock.deferWrites = false;
  rerender(
    <TerminalPanel
      terminal={{ ...terminal, initialLines: ["sortie suivante"] }}
      transport={new FixtureTransport()}
    />,
  );
  await waitFor(() => {
    expect(mock.instances.at(-1)?.scrollToLine).not.toHaveBeenCalled();
  });
});
