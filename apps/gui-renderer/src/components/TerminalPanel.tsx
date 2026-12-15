// SPDX-License-Identifier: Apache-2.0
/* eslint-disable jsx-a11y/no-noninteractive-tabindex, jsx-a11y/no-noninteractive-element-interactions -- Named overflow region supports native reading keys (WCAG 2.1.1), without application-mode semantics. */

import { useEffect, useMemo, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import "../styles/terminal-emulator.css";
import { Button } from "react-aria-components";
import { buildSendTerminalInputCommand } from "../ipc/terminalInput";
import type { CommandReceipt, TerminalProjection, TransportAdapter } from "../ipc/types";
import { extractErrorDetails } from "../spaces/shared";
import { formatPlainTerminalLog } from "../spaces/terminals/terminalReads";

/**
 * Intercepter `document.createElement("style")` pour que le moteur DOM de xterm.js
 * n'injecte jamais de balise `<style>` en ligne bloquée par `style-src` (`GUI-007`, `A04-101`).
 */
export function createCspSafeXtermDocument(baseDocument: Document): Document {
  return new Proxy(baseDocument, {
    get(target, prop) {
      if (prop === "createElement") {
        return (tagName: string, options?: ElementCreationOptions) => {
          if (tagName.toLowerCase() === "style") {
            const placeholder = target.createElement("span");
            placeholder.hidden = true;
            placeholder.setAttribute("aria-hidden", "true");
            placeholder.className = "xterm-neutralized-style";
            return placeholder;
          }
          return target.createElement(tagName, options);
        };
      }
      const value: unknown = Reflect.get(target, prop, target);
      return typeof value === "function"
        ? (value as (...args: unknown[]) => unknown).bind(target)
        : value;
    },
  });
}

function terminalFontMetrics(host: HTMLElement) {
  const style = window.getComputedStyle(host);
  const cssFontSize = parseFloat(style.fontSize) || 15;
  const scale = Number(host.ownerDocument.documentElement.dataset.uiScale);
  return {
    style,
    // The shell's active setting is already committed when this observer runs,
    // while a rem-dependent computed style can still reflect the prior layout.
    fontSize: [100, 125, 150, 200].includes(scale) ? (15 * scale) / 100 : cssFontSize,
    lineHeight: (parseFloat(style.lineHeight) || cssFontSize * 1.4) / cssFontSize,
  };
}

type ScrollAnchor = {
  terminalKey: string;
  historyKey: string;
  line: number;
  atBottom: boolean;
  logicalLine?: number;
  logicalColumn?: number;
};
type TerminalOutput = { text: string; historyKey: string };
type TerminalView = {
  host: HTMLElement;
  instance: Terminal;
  terminalKey: string;
  historyKey: string;
  rendered: string;
  pending: TerminalOutput | null;
  writing: boolean;
  ready: boolean;
  renderedOnce: boolean;
  disposed: boolean;
  // Only reading gestures or an explicit history-page change update this intent.
  // xterm notifications describe layout/parser state and cannot replace it.
  intent: ScrollAnchor;
  restoring: boolean;
  expectedViewportY: number | null;
};

function readScrollAnchor(view: TerminalView, atBottom?: boolean): ScrollAnchor {
  const active = view.instance.buffer.active;
  view.host.dataset.terminalViewportY = String(active.viewportY);
  view.host.dataset.terminalBaseY = String(active.baseY);
  const anchor: ScrollAnchor = {
    terminalKey: view.terminalKey,
    historyKey: view.intent.historyKey,
    line: active.viewportY,
    atBottom: atBottom ?? active.viewportY === active.baseY,
  };
  if (!anchor.atBottom && active.getLine(0)) {
    let logicalLine = 0;
    let start = 0;
    for (let row = 1; row <= active.viewportY; row += 1) {
      if (!active.getLine(row)?.isWrapped) {
        logicalLine += 1;
        start = row;
      }
    }
    anchor.logicalLine = logicalLine;
    anchor.logicalColumn = (active.viewportY - start) * view.instance.cols;
  }
  return anchor;
}

function viewportMatchesBuffer(view: TerminalView): boolean {
  const viewport = view.instance.element?.querySelector<HTMLElement>(".xterm-viewport");
  if (!viewport || viewport.clientHeight <= 0) return false;
  const rowHeight = viewport.clientHeight / view.instance.rows;
  // Match xterm Viewport._handleScroll: native thumb positions are pixels,
  // and xterm rounds them to a buffer row rather than snapping every pixel.
  return Math.round(viewport.scrollTop / rowHeight) === view.instance.buffer.active.viewportY;
}

function restoreScrollAnchor(view: TerminalView, anchor: ScrollAnchor, knownTransition = false) {
  if (view.restoring) return;
  const previousY = view.instance.buffer.active.viewportY;
  view.restoring = true;
  try {
    if (anchor.atBottom) {
      view.instance.scrollToBottom();
      return;
    }
    const buffer = view.instance.buffer.active;
    let target = anchor.line;
    if (anchor.logicalLine !== undefined && buffer.getLine(0)) {
      target = 0;
      let logicalLine = 0;
      while (target + 1 < buffer.length && logicalLine < anchor.logicalLine) {
        target += 1;
        if (!buffer.getLine(target)?.isWrapped) logicalLine += 1;
      }
      let end = target + 1;
      while (end < buffer.length && buffer.getLine(end)?.isWrapped) end += 1;
      target = Math.min(
        end - 1,
        target + Math.floor((anchor.logicalColumn ?? 0) / view.instance.cols),
      );
    }
    view.instance.scrollToLine(target);
  } finally {
    view.restoring = false;
    const currentY = view.instance.buffer.active.viewportY;
    // A passive render can observe the first native thumb event before xterm
    // updates ydisp. A no-op scroll must not invent a programmatic wait that
    // would reject the next valid native event. Writes/reflows still own sync.
    if (knownTransition || currentY !== previousY || view.expectedViewportY !== null)
      view.expectedViewportY = viewportMatchesBuffer(view) ? null : currentY;
    readScrollAnchor(view);
  }
}

/** Coalesce reads while xterm parses, without disposing a live scroll viewport. */
function flushTerminalOutput(view: TerminalView) {
  if (view.disposed || !view.ready || view.writing || !view.pending) return;
  const output = view.pending;
  view.pending = null;
  if (output.text === view.rendered && output.historyKey === view.historyKey) return;
  const changedPage = output.historyKey !== view.historyKey;
  if (changedPage)
    view.intent = {
      terminalKey: view.terminalKey,
      historyKey: output.historyKey,
      line: 0,
      atBottom: false,
    };
  const appending = !changedPage && output.text.startsWith(view.rendered);
  const text = appending ? output.text.slice(view.rendered.length) : output.text;
  view.writing = true;
  if (!appending) view.instance.reset();
  const complete = () => {
    if (view.disposed) return;
    view.rendered = output.text;
    view.historyKey = output.historyKey;
    restoreScrollAnchor(view, view.intent, true);
    view.writing = false;
    flushTerminalOutput(view);
  };
  if (text.length > 0) view.instance.write(text, complete);
  else complete();
}

type TerminalPanelProps = {
  terminal: TerminalProjection | null;
  transport: TransportAdapter;
  emptyLabel?: string;
  showInput?: boolean;
  onInputSent?: () => void;
  historyKey?: string;
};

export function TerminalPanel({
  terminal,
  transport,
  emptyLabel = "Aucun terminal actif rattaché au service local.",
  showInput = true,
  onInputSent,
  historyKey = "live",
}: TerminalPanelProps) {
  const xtermHostRef = useRef<HTMLDivElement | null>(null);
  const terminalViewRef = useRef<TerminalView | null>(null);
  const [rendererEpoch, setRendererEpoch] = useState(0);
  const scrollAnchorRef = useRef<ScrollAnchor | null>(null);
  const userScrollRef = useRef(false);
  const captureUserScroll = (atBottom?: boolean) => {
    const view = terminalViewRef.current;
    if (view && !view.disposed && !view.restoring) view.intent = readScrollAnchor(view, atBottom);
  };
  const ptyInputRef = useRef<HTMLInputElement | null>(null);
  const [commandInput, setCommandInput] = useState("");
  const [inputSeq, setInputSeq] = useState<number>(terminal?.nextInputSeq ?? 1);
  const [extraLinesState, setExtraLinesState] = useState<{
    key: string;
    lines: string[];
  }>({ key: "", lines: [] });
  const [lastReceipt, setLastReceipt] = useState<CommandReceipt | null>(null);
  const [statusMessage, setStatusMessage] = useState<string>("Lecture bornée active");

  const terminalKey = terminal
    ? `${terminal.terminalId ?? "proc"}:${terminal.processRunUuid}:${String(terminal.fence)}`
    : "none";

  const lines = useMemo<readonly string[]>(() => {
    const base = terminal?.initialLines ?? [];
    const extra = extraLinesState.key === terminalKey ? extraLinesState.lines : [];
    return [...base, ...extra].slice(-2000);
  }, [extraLinesState, terminal, terminalKey]);

  const output = useMemo(() => ({ text: lines.join("\r\n"), historyKey }), [lines, historyKey]);
  const latestOutputRef = useRef(output);
  useEffect(() => {
    latestOutputRef.current = output;
  }, [output]);

  useEffect(() => {
    setInputSeq(terminal?.nextInputSeq ?? 1);
  }, [terminalKey, terminal?.nextInputSeq]);

  useEffect(() => {
    const host = xtermHostRef.current;
    if (!host || terminalKey === "none") {
      return;
    }

    let instance: Terminal | null = null;
    let resizeObserver: ResizeObserver | null = null;
    let scrollSubscription: { dispose: () => void } | null = null;
    let renderSubscription: { dispose: () => void } | null = null;
    let scaleObserver: MutationObserver | null = null;
    let disposed = false;
    let resizing = false;
    let view: TerminalView | null = null;
    let measureContext: CanvasRenderingContext2D | null = null;
    let viewportElement: HTMLElement | null = null;
    const nativeViewportScroll = () => {
      if (!view || view.disposed || !view.ready || view.writing || resizing || view.restoring)
        return;
      if (view.expectedViewportY !== null) {
        if (
          view.instance.buffer.active.viewportY === view.expectedViewportY &&
          viewportMatchesBuffer(view)
        )
          view.expectedViewportY = null;
        return;
      }
      // xterm suppresses its public onScroll for native scrollbar events. Its
      // viewport listener has already updated the buffer before this listener.
      // Accept that settled pair, without requiring a pointer event from browser chrome.
      if (viewportMatchesBuffer(view)) view.intent = readScrollAnchor(view);
    };
    const endPointerScroll = () => {
      if (view && !view.disposed && userScrollRef.current) view.intent = readScrollAnchor(view);
      userScrollRef.current = false;
    };
    let gestureRemainder = 0;
    let touchY: number | null = null;
    const rowHeight = () => {
      const row = instance?.element?.querySelector<HTMLElement>(".xterm-rows > div");
      const metrics = terminalFontMetrics(host);
      return row?.getBoundingClientRect().height || metrics.fontSize * metrics.lineHeight;
    };
    const scrollFromGesture = (lines: number) => {
      if (!view || view.disposed) return;
      gestureRemainder += lines;
      const wholeLines = Math.trunc(gestureRemainder);
      if (!wholeLines) return;
      gestureRemainder -= wholeLines;
      userScrollRef.current = true;
      try {
        view.instance.scrollLines(wholeLines);
        view.intent = readScrollAnchor(view);
      } finally {
        userScrollRef.current = false;
      }
    };
    const touchStart = (event: TouchEvent) => {
      touchY = event.touches.length === 1 ? (event.touches[0]?.clientY ?? null) : null;
    };
    const touchMove = (event: TouchEvent) => {
      const current = event.touches.length === 1 ? event.touches[0]?.clientY : undefined;
      if (touchY === null || current === undefined) return;
      scrollFromGesture((touchY - current) / rowHeight());
      touchY = current;
      event.preventDefault();
      event.stopPropagation();
    };
    const touchEnd = () => {
      touchY = null;
    };
    const fonts = Reflect.get(host.ownerDocument, "fonts") as FontFaceSet | undefined;
    const flushWhenMeasured = () => {
      if (!view || view.disposed || view.ready || !view.renderedOnce) return;
      const viewport = view.instance.element?.querySelector(".xterm-viewport");
      if (!(viewport instanceof HTMLElement) || viewport.clientHeight <= 0) return;
      view.ready = true;
      flushTerminalOutput(view);
    };
    const fit = () => {
      if (!instance || disposed) return;
      const hostWidth = host.clientWidth;
      const { style, fontSize, lineHeight } = terminalFontMetrics(host);
      const fontFamily = style.fontFamily || 'ui-monospace, "SF Mono", Menlo, monospace';
      if (
        instance.options.fontSize !== fontSize ||
        instance.options.fontFamily !== fontFamily ||
        instance.options.lineHeight !== lineHeight
      ) {
        // The CSP-safe DOM renderer cannot invalidate its private glyph-spacing
        // cache through xterm's public API. Rebuild only this view with the new
        // font. The process, lease, input sequence and focusable host are retained.
        setRendererEpoch((epoch) => epoch + 1);
        return;
      }
      // Measure one cell with the exact configured font. xterm's DOM width cache
      // contains multi-character samples and may still describe its prior font.
      if (measureContext)
        measureContext.font = `${String(fontSize)}px ${instance.options.fontFamily}`;
      const measuredWidth = measureContext?.measureText("W").width;
      const cellWidth = measuredWidth && measuredWidth > 0 ? measuredWidth : fontSize * 0.6;
      const padding = (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0);
      const width = hostWidth - padding;
      if (width > 0) {
        const cols = Math.max(2, Math.min(120, Math.floor(width / cellWidth)));
        if (instance.cols !== cols) {
          const anchor = view?.intent;
          resizing = true;
          try {
            instance.resize(cols, 10);
            if (view && anchor) {
              restoreScrollAnchor(view, anchor, true);
              readScrollAnchor(view);
            }
          } finally {
            resizing = false;
          }
        }
      }
      host.dataset.terminalFontSize = String(instance.options.fontSize);
      host.dataset.terminalLineHeight = String(instance.options.lineHeight);
      host.dataset.terminalCols = String(instance.cols);
      flushWhenMeasured();
    };
    try {
      measureContext = host.ownerDocument.createElement("canvas").getContext("2d");
      const { style, fontSize, lineHeight } = terminalFontMetrics(host);
      instance = new Terminal({
        convertEol: true,
        disableStdin: true,
        scrollback: 2000,
        allowProposedApi: false,
        documentOverride: createCspSafeXtermDocument(host.ownerDocument),
        fontFamily: style.fontFamily || 'ui-monospace, "SF Mono", Menlo, monospace',
        fontSize,
        lineHeight,
        theme: {
          background: "#11151d",
          foreground: "#f5f5f0",
          cursor: "#f5f5f0",
          cursorAccent: "#11151d",
          selectionBackground: "#264f78",
        },
        // Neutralise explicitement les liens OSC 8 (ADR-03).
        linkHandler: {
          activate: () => {},
        },
        rows: 10,
        cols: 64,
      });
      instance.open(host);
      // Keep old cells physically stable until the replacement view is ready.
      // The global rem change must not resize an existing DOM renderer first.
      if (instance.element) {
        instance.element.style.fontSize = `${String(fontSize)}px`;
        instance.element.style.fontFamily = instance.options.fontFamily ?? "monospace";
        instance.element.style.lineHeight = String(lineHeight);
      }
      // Input is exposed by our labelled field; the disabled internal textarea
      // must not interrupt keyboard access from the scroll region to its mirror.
      if (instance.textarea) instance.textarea.tabIndex = -1;
      // Chromium also makes overflow containers implicit tab stops. The outer
      // named region owns reading keys; its anonymous viewport is redundant.
      const viewport = instance.element?.querySelector<HTMLElement>(".xterm-viewport");
      if (viewport) viewport.tabIndex = -1;
      fit();
      const initial = latestOutputRef.current;
      const saved = scrollAnchorRef.current;
      view = {
        host,
        instance,
        terminalKey,
        historyKey: initial.historyKey,
        rendered: "",
        pending: initial,
        writing: false,
        ready: false,
        renderedOnce: false,
        disposed: false,
        restoring: false,
        expectedViewportY: null,
        intent:
          saved?.terminalKey === terminalKey && saved.historyKey === initial.historyKey
            ? saved
            : { terminalKey, historyKey: initial.historyKey, line: 0, atBottom: true },
      };
      terminalViewRef.current = view;
      viewportElement = instance.element?.querySelector<HTMLElement>(".xterm-viewport") ?? null;
      viewportElement?.addEventListener("scroll", nativeViewportScroll);
      // Native wheel scrolling is asynchronous. Apply the public xterm scroll
      // operation and its reading intent together instead of guessing its timing.
      instance.attachCustomWheelEventHandler((event) => {
        if (event.ctrlKey || event.metaKey || event.shiftKey || !event.deltaY) return true;
        const lines =
          event.deltaMode === 1
            ? event.deltaY
            : event.deltaMode === 2
              ? event.deltaY * (instance?.rows ?? 10)
              : event.deltaY / rowHeight();
        scrollFromGesture(lines);
        event.preventDefault();
        return false;
      });
      host.addEventListener("touchstart", touchStart, { passive: true });
      host.addEventListener("touchmove", touchMove, { passive: false, capture: true });
      host.addEventListener("touchend", touchEnd);
      host.addEventListener("touchcancel", touchEnd);
      // Complete xterm's initial render/dimension pass before replaying history.
      // Earlier writes let the viewport compute its scroll area before that pass.
      renderSubscription = instance.onRender(() => {
        if (view && !view.disposed && !view.ready) {
          view.renderedOnce = true;
          flushWhenMeasured();
        } else if (view && !view.disposed && !view.writing && !resizing) {
          restoreScrollAnchor(view, view.intent);
        }
      });
      scrollSubscription = instance.onScroll(() => {
        if (!view || view.disposed) return;
        if (userScrollRef.current && !view.restoring) view.intent = readScrollAnchor(view);
        else if (view.ready && !view.writing && !resizing && !view.restoring)
          restoreScrollAnchor(view, view.intent);
        else readScrollAnchor(view);
      });
      readScrollAnchor(view);
      flushTerminalOutput(view);
      if (typeof ResizeObserver === "function") {
        resizeObserver = new ResizeObserver(fit);
        resizeObserver.observe(host);
      }
      scaleObserver = new MutationObserver(fit);
      scaleObserver.observe(host.ownerDocument.documentElement, {
        attributes: true,
        attributeFilter: ["data-ui-scale", "style", "class"],
      });
      window.addEventListener("resize", fit);
      window.addEventListener("pointerup", endPointerScroll);
      window.addEventListener("pointercancel", endPointerScroll);
      fonts?.addEventListener("loadingdone", fit);
      void fonts?.ready.then(fit);
    } catch {
      // Environnement headless sans Canvas 2D (ex: jsdom) : le miroir texte accessible prend le relais.
      terminalViewRef.current = null;
    }

    return () => {
      disposed = true;
      if (view) {
        scrollAnchorRef.current = view.intent;
        view.disposed = true;
      }
      renderSubscription?.dispose();
      viewportElement?.removeEventListener("scroll", nativeViewportScroll);
      host.removeEventListener("touchstart", touchStart);
      host.removeEventListener("touchmove", touchMove, true);
      host.removeEventListener("touchend", touchEnd);
      host.removeEventListener("touchcancel", touchEnd);
      scrollSubscription?.dispose();
      resizeObserver?.disconnect();
      scaleObserver?.disconnect();
      window.removeEventListener("resize", fit);
      window.removeEventListener("pointerup", endPointerScroll);
      window.removeEventListener("pointercancel", endPointerScroll);
      fonts?.removeEventListener("loadingdone", fit);
      terminalViewRef.current = null;
      instance?.dispose();
    };
  }, [terminalKey, rendererEpoch]);

  useEffect(() => {
    const view = terminalViewRef.current;
    if (!view || view.terminalKey !== terminalKey) return;
    view.pending = output;
    flushTerminalOutput(view);
  }, [output, terminalKey, rendererEpoch]);

  if (!terminal) {
    return (
      <section className="panel-card terminal-output-panel" aria-labelledby="terminal-panel-title">
        <div className="panel-header">
          <div>
            <h2 id="terminal-panel-title" className="panel-title">
              Terminal
            </h2>
          </div>
          <span className="badge">Inactif</span>
        </div>
        <p className="space-empty-note" role="status" data-testid="terminal-empty-state">
          {emptyLabel}
        </p>
      </section>
    );
  }

  const effectiveSeq = Math.max(inputSeq, terminal.nextInputSeq ?? 1);
  const canSend = Boolean(
    terminal.projectId && terminal.terminalId && terminal.leaseId && commandInput.trim().length > 0,
  );

  const handleSendCommand = async (): Promise<void> => {
    const command = buildSendTerminalInputCommand({
      projectId: terminal.projectId ?? null,
      terminalId: terminal.terminalId ?? null,
      processRunUuid: terminal.processRunUuid,
      leaseId: terminal.leaseId,
      fence: terminal.fence,
      controlRevision: terminal.controlRevision ?? terminal.fence,
      inputSeq: effectiveSeq,
      inputText: commandInput,
    });
    if (!command) {
      return;
    }
    try {
      const receipt = await transport.submitCommand("SendTerminalInput", command);
      setLastReceipt(receipt);
      if (receipt.state === "accepted" || receipt.state === "completed") {
        const echoLine = `> [SendTerminalInput seq=${String(effectiveSeq)}] ${commandInput.trim()}`;
        setExtraLinesState((prev) => ({
          key: terminalKey,
          lines: prev.key === terminalKey ? [...prev.lines, echoLine].slice(-2000) : [echoLine],
        }));
        setStatusMessage(`Reçu ${receipt.state} (${receipt.receipt_id})`);
        setCommandInput("");
        setInputSeq(effectiveSeq + 1);
        onInputSent?.();
      } else {
        setStatusMessage(`Envoi refusé (${receipt.state})`);
        ptyInputRef.current?.focus();
      }
    } catch (error) {
      const details = extractErrorDetails(error);
      setStatusMessage(`Échec envoi PTY : ${details.message}`);
      ptyInputRef.current?.focus();
    }
  };

  return (
    <section className="panel-card terminal-output-panel" aria-labelledby="terminal-panel-title">
      <div className="panel-header">
        <div>
          <h2 id="terminal-panel-title" className="panel-title">
            Terminal
          </h2>
          <details className="local-disclosure">
            <summary>Détails techniques du terminal</summary>
            <p className="mono terminal-details-meta">
              process_run_uuid={terminal.processRunUuid} · worktree={terminal.worktree} · bail=
              {terminal.leaseId ?? "non acquis"} (barrière {terminal.fence})
            </p>
          </details>
        </div>
        {showInput ? (
          <div className="header-meta">
            <span className="badge" role="status">
              {statusMessage}
            </span>
          </div>
        ) : null}
      </div>

      <div
        ref={xtermHostRef}
        className="xterm-host terminal-emulator"
        data-testid="xterm-container"
        role="region"
        aria-label="Vue émulateur terminal"
        tabIndex={0}
        onKeyDown={(event) => {
          if (
            event.altKey ||
            event.ctrlKey ||
            event.metaKey ||
            event.target !== event.currentTarget
          )
            return;
          const view = terminalViewRef.current;
          if (
            !view ||
            !["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End"].includes(event.key)
          )
            return;
          const instance = view.instance;
          const previousY = instance.buffer.active.viewportY;
          userScrollRef.current = true;
          try {
            switch (event.key) {
              case "ArrowUp":
                instance.scrollLines(-1);
                break;
              case "ArrowDown":
                instance.scrollLines(1);
                break;
              case "PageUp":
                instance.scrollPages(-1);
                break;
              case "PageDown":
                instance.scrollPages(1);
                break;
              case "Home":
                instance.scrollToTop();
                break;
              case "End":
                instance.scrollToBottom();
                break;
              default:
                return;
            }
            const atBottom =
              event.key === "End"
                ? true
                : ["Home", "ArrowUp", "PageUp"].includes(event.key)
                  ? false
                  : undefined;
            captureUserScroll(atBottom);
            if (instance.buffer.active.viewportY !== previousY)
              view.expectedViewportY = viewportMatchesBuffer(view)
                ? null
                : instance.buffer.active.viewportY;
          } finally {
            userScrollRef.current = false;
          }
          event.preventDefault();
        }}
        onPointerDownCapture={() => {
          userScrollRef.current = true;
        }}
        onPointerUpCapture={() => {
          captureUserScroll();
          userScrollRef.current = false;
        }}
        onPointerCancel={() => {
          captureUserScroll();
          userScrollRef.current = false;
        }}
      />

      <details className="local-disclosure terminal-text-view">
        <summary>Sortie en texte</summary>
        <pre className="mono space-code-preview" aria-label="Journal textuel borné du terminal">
          {formatPlainTerminalLog(lines)}
        </pre>
      </details>

      {showInput ? (
        <form
          className="space-inline-form space-mt-2"
          onSubmit={(event) => {
            event.preventDefault();
            void handleSendCommand();
          }}
        >
          <label className="space-field">
            <span>Commande</span>
            <input
              ref={ptyInputRef}
              className="control-input mono"
              data-testid="terminals-pty-input"
              value={commandInput}
              placeholder="Saisir une commande"
              onChange={(e) => {
                setCommandInput(e.currentTarget.value);
              }}
            />
          </label>
          <Button
            type="submit"
            className="control-button control-button-primary"
            isDisabled={!canSend}
          >
            Envoyer au terminal
          </Button>
        </form>
      ) : null}

      {lastReceipt ? (
        <p className="mono terminal-receipt-note">
          Dernier reçu : {lastReceipt.receipt_id} · état={lastReceipt.state} · rev=
          {lastReceipt.new_revision}
        </p>
      ) : null}
    </section>
  );
}
