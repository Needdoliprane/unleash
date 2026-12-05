// SPDX-License-Identifier: Apache-2.0

import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ITerminalInitOnlyOptions, ITerminalOptions } from "@xterm/xterm";
import { TerminalPanel } from "../components/TerminalPanel";
import { FixtureTransport } from "../test/fixtureTransport";
import type { TerminalProjection } from "../ipc/types";

type MockActiveBuffer = {
  viewportY: number;
  baseY: number;
  length?: number;
  getLine?: (index: number) => { isWrapped: boolean } | undefined;
};

const mock = vi.hoisted(() => ({
  instances: [] as {
    textarea: HTMLTextAreaElement;
    element: HTMLElement | undefined;
    write: ReturnType<typeof vi.fn>;
    reset: ReturnType<typeof vi.fn>;
    options: ITerminalOptions;
    cols: number;
    rows: number;
    dispose: ReturnType<typeof vi.fn>;
    resize: ReturnType<typeof vi.fn>;
    buffer: { active: MockActiveBuffer };
    scrollToLine: ReturnType<typeof vi.fn>;
    scrollPages: ReturnType<typeof vi.fn>;
    scrollLines: ReturnType<typeof vi.fn>;
    scrollToTop: ReturnType<typeof vi.fn>;
    scrollToBottom: ReturnType<typeof vi.fn>;
  }[],
  pendingWrites: [] as (() => void)[],
  logicalBuffer: false,
  deferRender: false,
  viewportHeight: 230,
  render: () => {},
  deferWrites: false,
  fontSize: "15px",
  width: 252,
  resize: () => {},
  scroll: () => {},
  wheel: (event: WheelEvent): boolean => !event.defaultPrevented,
}));

vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    options: ITerminalOptions;
    cols: number;
    rows: number;
    element: HTMLElement | undefined;
    textarea = document.createElement("textarea");
    dispose = vi.fn();
    buffer: { active: MockActiveBuffer } = {
      active: { viewportY: 0, baseY: 0, getLine: () => undefined },
    };
    scrollToLine = vi.fn((line: number) => {
      this.buffer.active.viewportY = line;
    });
    scrollToBottom = vi.fn(() => {
      this.buffer.active.viewportY = this.buffer.active.baseY;
    });
    scrollPages = vi.fn();
    scrollLines = vi.fn();
    scrollToTop = vi.fn();
    attachCustomWheelEventHandler(callback: (event: WheelEvent) => boolean) {
      mock.wheel = callback;
    }
    reset = vi.fn();
    onRender = vi.fn((callback: () => void) => {
      mock.render = callback;
      if (!mock.deferRender) callback();
      return { dispose: vi.fn() };
    });
    onScroll = vi.fn((callback: () => void) => {
      mock.scroll = callback;
      return { dispose: vi.fn() };
    });
    write = vi.fn((_text: string, callback?: () => void) => {
      if (mock.deferWrites && callback) mock.pendingWrites.push(callback);
      else callback?.();
    });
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
      if (mock.logicalBuffer)
        this.buffer.active = {
          viewportY: 0,
          baseY: 20,
          length: 40,
          getLine: (index) =>
            index < 40 ? { isWrapped: this.options.fontSize === 30 && index % 2 === 1 } : undefined,
        };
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
      const viewport = document.createElement("div");
      viewport.className = "xterm-viewport";
      Object.defineProperty(viewport, "clientHeight", { get: () => mock.viewportHeight });
      this.element.append(measure, this.textarea, viewport);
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

function userScroll() {
  const host = screen.getByRole("region", { name: "Vue émulateur terminal" });
  fireEvent.pointerDown(host);
  mock.scroll();
  fireEvent.pointerUp(host);
}

describe("F-01 / T-F014-010 — métriques du terminal", () => {
  beforeEach(() => {
    mock.instances.length = 0;
    mock.deferRender = false;
    mock.deferWrites = false;
    mock.pendingWrites.length = 0;
    mock.viewportHeight = 230;
    mock.logicalBuffer = false;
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
    instance.buffer.active = { ...instance.buffer.active, viewportY: 4, baseY: 20 };
    userScroll();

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

  it("ignore les positions transitoires émises sous la nouvelle fonte avant reconstruction", async () => {
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
    const instance = mock.instances[0];
    if (!instance) throw new Error("Émulateur absent");
    instance.buffer.active = { ...instance.buffer.active, viewportY: 20, baseY: 20 };
    mock.scroll();
    act(() => {
      document.documentElement.setAttribute("data-ui-scale", "200");
      instance.buffer.active.viewportY = 10;
      mock.scroll();
    });
    await waitFor(() => {
      expect(mock.instances.at(-1)?.options.fontSize).toBe(30);
    });
    expect(mock.instances.at(-1)?.scrollToLine).not.toHaveBeenCalled();
  });

  it("garde la fonte physique de chaque vue égale à ses cellules pendant le changement global", async () => {
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
    const instance = mock.instances[0];
    expect(instance?.element?.style.fontSize).toBe("15px");
    act(() => {
      document.documentElement.setAttribute("data-ui-scale", "200");
      expect(instance?.element?.style.fontSize).toBe("15px");
    });
    await waitFor(() => {
      expect(mock.instances.at(-1)?.options.fontSize).toBe(30);
    });
    expect(mock.instances.at(-1)?.element?.style.fontSize).toBe("30px");
  });

  it("attend le premier rendu public avant de rejouer le journal dans la vue neuve", () => {
    mock.deferRender = true;
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
    expect(mock.instances[0]?.write).not.toHaveBeenCalled();
    act(() => {
      mock.render();
    });
    expect(mock.instances[0]?.write).toHaveBeenCalled();
    mock.deferRender = false;
  });

  it("attend une hauteur physique non nulle même si le premier onRender est déjà émis", () => {
    mock.viewportHeight = 0;
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
    expect(mock.instances[0]?.write).not.toHaveBeenCalled();
    act(() => {
      mock.viewportHeight = 230;
      mock.resize();
    });
    expect(mock.instances[0]?.write).toHaveBeenCalledOnce();
  });

  it("restaure la même ligne logique lorsque la nouvelle fonte double son repli", async () => {
    mock.logicalBuffer = true;
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
    const instance = mock.instances[0];
    if (!instance) throw new Error("Émulateur absent");
    instance.buffer.active.viewportY = 4;
    userScroll();
    act(() => {
      document.documentElement.setAttribute("data-ui-scale", "200");
    });
    await waitFor(() => {
      expect(mock.instances.at(-1)?.options.fontSize).toBe(30);
    });
    expect(mock.instances.at(-1)?.scrollToLine).toHaveBeenCalledWith(8);
  });

  it("restaure l’intention du bas après un resize de largeur qui déplace le viewport", () => {
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
    const instance = mock.instances[0];
    if (!instance) throw new Error("Émulateur absent");
    instance.buffer.active = { ...instance.buffer.active, viewportY: 20, baseY: 20 };
    mock.scroll();
    instance.resize.mockImplementation((cols: number, rows: number) => {
      instance.cols = cols;
      instance.rows = rows;
      instance.buffer.active.viewportY = 9;
      instance.buffer.active.baseY = 24;
      mock.scroll();
    });
    act(() => {
      mock.width = 390;
      mock.resize();
    });
    expect(instance.buffer.active.viewportY).toBe(24);
  });

  it("permet de lire et retrouver le bas au clavier depuis la région de défilement", () => {
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
    const host = screen.getByRole("region", { name: "Vue émulateur terminal" });
    const instance = mock.instances[0];
    host.focus();
    fireEvent.keyDown(host, { key: "PageUp" });
    expect(instance?.scrollPages).toHaveBeenCalledWith(-1);
    fireEvent.keyDown(host, { key: "ArrowDown" });
    expect(instance?.scrollLines).toHaveBeenCalledWith(1);
    fireEvent.keyDown(host, { key: "Home" });
    expect(instance?.scrollToTop).toHaveBeenCalledOnce();
    fireEvent.keyDown(host, { key: "End" });
    expect(instance?.scrollToBottom).toHaveBeenCalled();
    expect(host).toHaveFocus();
    expect(host.querySelector(".xterm-viewport")).toHaveAttribute("tabindex", "-1");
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

  it.each(["wheel", "touch"])("applique le geste %s et sa position de lecture ensemble", (kind) => {
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
    const instance = mock.instances[0];
    if (!instance) throw new Error("Émulateur absent");
    instance.buffer.active = { ...instance.buffer.active, viewportY: 20, baseY: 20 };
    instance.scrollLines.mockImplementation((lines: number) => {
      instance.buffer.active.viewportY = Math.max(
        0,
        Math.min(20, instance.buffer.active.viewportY + lines),
      );
      mock.scroll();
    });
    if (kind === "wheel") {
      const event = new WheelEvent("wheel", { deltaY: -23, cancelable: true });
      expect(mock.wheel(event)).toBe(false);
      expect(event.defaultPrevented).toBe(true);
    } else {
      const host = screen.getByRole("region", { name: "Vue émulateur terminal" });
      fireEvent.touchStart(host, { touches: [{ clientY: 100 }] });
      fireEvent.touchMove(host, { touches: [{ clientY: 123 }] });
    }
    expect(instance.buffer.active.viewportY).toBe(19);
  });

  it.each([4, 12])(
    "adopte le défilement natif vers la ligne %i sans événement de pointeur",
    (line) => {
      render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
      const instance = mock.instances[0];
      if (!instance) throw new Error("Émulateur absent");
      instance.buffer.active.baseY = 20;
      instance.buffer.active.viewportY = line;
      const viewport = instance.element?.querySelector<HTMLElement>(".xterm-viewport");
      if (!viewport) throw new Error("Viewport absent");
      viewport.scrollTop = line * 23 + 5;
      // xterm handles native scrollbar scrolls with suppressScrollEvent=true:
      // the buffer changes and renders, without its public onScroll callback.
      fireEvent.scroll(viewport);
      act(() => {
        mock.render();
      });
      expect(instance.buffer.active.viewportY).toBe(line);
      act(() => {
        mock.resize();
      });
      expect(instance.buffer.active.viewportY).toBe(line);
    },
  );

  it("ne crée pas d'attente sur le rendu sans mouvement précédant le premier drag natif rapide", () => {
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
    const instance = mock.instances[0];
    const viewport = instance?.element?.querySelector<HTMLElement>(".xterm-viewport");
    if (!instance || !viewport) throw new Error("Émulateur absent");
    instance.buffer.active.baseY = 20;
    instance.buffer.active.viewportY = 0;
    instance.scrollToTop.mockImplementation(() => {
      instance.buffer.active.viewportY = 0;
    });
    fireEvent.keyDown(screen.getByRole("region", { name: "Vue émulateur terminal" }), {
      key: "Home",
    });
    // xterm consumes one previously flagged DOM notification without moving ydisp.
    viewport.scrollTop = 4 * 23 + 5;
    fireEvent.scroll(viewport);
    act(() => {
      mock.render();
    });
    // The following native notification updates ydisp, suppressing public onScroll.
    instance.buffer.active.viewportY = 8;
    viewport.scrollTop = 8 * 23 + 5;
    fireEvent.scroll(viewport);
    act(() => {
      mock.render();
    });
    expect(instance.buffer.active.viewportY).toBe(8);
    act(() => {
      mock.resize();
    });
    expect(instance.buffer.active.viewportY).toBe(8);
  });

  it("conserve End seul devant un scroll DOM interne avant une nouvelle position native", () => {
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
    const instance = mock.instances[0];
    if (!instance) throw new Error("Émulateur absent");
    const viewport = instance.element?.querySelector<HTMLElement>(".xterm-viewport");
    if (!viewport) throw new Error("Viewport absent");
    instance.buffer.active.baseY = 20;
    fireEvent.keyDown(screen.getByRole("region", { name: "Vue émulateur terminal" }), {
      key: "End",
    });
    act(() => {
      mock.render();
    });
    // A delayed internal scroll can still describe the old top during reflow.
    instance.buffer.active.viewportY = 0;
    viewport.scrollTop = 0;
    fireEvent.scroll(viewport);
    act(() => {
      mock.render();
    });
    expect(instance.buffer.active.viewportY).toBe(20);
    viewport.scrollTop = 20 * 23;
    fireEvent.scroll(viewport);
    // Once the requested position is observed, a native drag owns the new anchor.
    instance.buffer.active.viewportY = 8;
    viewport.scrollTop = 8 * 23;
    fireEvent.scroll(viewport);
    act(() => {
      mock.render();
    });
    expect(instance.buffer.active.viewportY).toBe(8);
  });

  it("attend la convergence du scroll programmatique avant d'adopter une nouvelle position native", () => {
    const transport = new FixtureTransport();
    const { rerender } = render(<TerminalPanel terminal={terminal} transport={transport} />);
    const instance = mock.instances[0];
    if (!instance) throw new Error("Émulateur absent");
    const viewport = instance.element?.querySelector<HTMLElement>(".xterm-viewport");
    if (!viewport) throw new Error("Viewport absent");
    instance.buffer.active.baseY = 20;
    fireEvent.keyDown(screen.getByRole("region", { name: "Vue émulateur terminal" }), {
      key: "End",
    });
    rerender(
      <TerminalPanel
        terminal={{ ...terminal, initialLines: [...terminal.initialLines, "Flux nouveau"] }}
        transport={transport}
      />,
    );
    // A delayed internal scroll can still describe the old top during reflow.
    instance.buffer.active.viewportY = 0;
    viewport.scrollTop = 0;
    fireEvent.scroll(viewport);
    act(() => {
      mock.render();
    });
    expect(instance.buffer.active.viewportY).toBe(20);
    viewport.scrollTop = 20 * 23;
    fireEvent.scroll(viewport);
    // Once the requested position is observed, a native drag owns the new anchor.
    instance.buffer.active.viewportY = 8;
    viewport.scrollTop = 8 * 23;
    fireEvent.scroll(viewport);
    act(() => {
      mock.render();
    });
    expect(instance.buffer.active.viewportY).toBe(8);
  });

  it("ne transforme pas un clamp interne de viewport en intention de lire le haut", () => {
    render(<TerminalPanel terminal={terminal} transport={new FixtureTransport()} />);
    const instance = mock.instances[0];
    if (!instance) throw new Error("Émulateur absent");
    instance.buffer.active = { ...instance.buffer.active, viewportY: 20, baseY: 20 };
    fireEvent.keyDown(screen.getByRole("region", { name: "Vue émulateur terminal" }), {
      key: "End",
    });
    instance.buffer.active.viewportY = 0;
    mock.scroll();
    expect(instance.buffer.active.viewportY).toBe(20);
  });

  it.each(["Home", "End"])(
    "respecte la nouvelle intention %s pendant une écriture en cours",
    (key) => {
      const transport = new FixtureTransport();
      const { rerender } = render(<TerminalPanel terminal={terminal} transport={transport} />);
      const instance = mock.instances[0];
      if (!instance) throw new Error("Émulateur absent");
      instance.buffer.active = {
        ...instance.buffer.active,
        viewportY: key === "Home" ? 20 : 0,
        baseY: 20,
      };
      userScroll();
      instance.scrollToTop.mockImplementation(() => {
        instance.buffer.active.viewportY = 0;
        mock.scroll();
      });
      instance.scrollToBottom.mockImplementation(() => {
        instance.buffer.active.viewportY = 20;
        mock.scroll();
      });
      mock.deferWrites = true;
      rerender(
        <TerminalPanel
          terminal={{ ...terminal, initialLines: [...terminal.initialLines, "Flux nouveau"] }}
          transport={transport}
        />,
      );
      fireEvent.keyDown(screen.getByRole("region", { name: "Vue émulateur terminal" }), { key });
      act(() => {
        for (const complete of mock.pendingWrites.splice(0)) complete();
      });
      mock.deferWrites = false;
      expect(instance.buffer.active.viewportY).toBe(key === "Home" ? 0 : 20);
    },
  );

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
  mock.pendingWrites.length = 0;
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
  act(() => {
    for (const complete of mock.pendingWrites.splice(0)) complete();
  });
  await waitFor(() => {
    expect(mock.instances.at(-1)?.scrollToLine).not.toHaveBeenCalled();
  });
});

it("conserve l’émulateur et le focus quand le journal avance pour la même session", () => {
  const transport = new FixtureTransport();
  const { rerender } = render(<TerminalPanel terminal={terminal} transport={transport} />);
  const first = mock.instances.at(-1);
  screen.getByRole("region", { name: "Vue émulateur terminal" }).focus();
  rerender(
    <TerminalPanel
      terminal={{ ...terminal, initialLines: [...terminal.initialLines, "FluxAutoV2 001 ÉTÉ"] }}
      transport={transport}
    />,
  );
  expect(mock.instances.at(-1)).toBe(first);
  expect(first?.dispose).not.toHaveBeenCalled();
  expect(screen.getByRole("region", { name: "Vue émulateur terminal" })).toHaveFocus();
});

it("sérialise les écritures et remplace correctement une page ou une rotation", () => {
  mock.deferWrites = false;
  mock.pendingWrites.length = 0;
  const transport = new FixtureTransport();
  const { rerender } = render(
    <TerminalPanel terminal={{ ...terminal, initialLines: ["abc"] }} transport={transport} />,
  );
  const view = mock.instances.at(-1);
  mock.deferWrites = true;
  rerender(
    <TerminalPanel terminal={{ ...terminal, initialLines: ["abcd"] }} transport={transport} />,
  );
  const count = view?.write.mock.calls.length;
  rerender(
    <TerminalPanel terminal={{ ...terminal, initialLines: ["abcdef"] }} transport={transport} />,
  );
  expect(view?.write).toHaveBeenCalledTimes(count ?? 0);
  mock.deferWrites = false;
  act(() => {
    for (const complete of mock.pendingWrites.splice(0)) complete();
  });
  expect(view?.write).toHaveBeenLastCalledWith("ef", expect.any(Function));
  rerender(
    <TerminalPanel
      terminal={{ ...terminal, initialLines: ["historique"] }}
      transport={transport}
      historyKey="page:4096"
    />,
  );
  expect(view?.reset).toHaveBeenCalledTimes(1);
  expect(view?.write).toHaveBeenLastCalledWith("historique", expect.any(Function));
  rerender(
    <TerminalPanel
      terminal={{ ...terminal, initialLines: ["rotation"] }}
      transport={transport}
      historyKey="page:4096"
    />,
  );
  expect(view?.reset).toHaveBeenCalledTimes(2);
  expect(mock.instances.at(-1)).toBe(view);
});
