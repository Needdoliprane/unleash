// SPDX-License-Identifier: Apache-2.0
/* eslint-disable jsx-a11y/no-noninteractive-tabindex -- Named overflow region needs keyboard scrolling (WCAG 2.1.1). */

import { useEffect, useMemo, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import "../styles/terminal-emulator.css";
import { Button } from "react-aria-components";
import { buildSendTerminalInputCommand } from "../ipc/terminalInput";
import type { CommandReceipt, TerminalProjection, TransportAdapter } from "../ipc/types";
import { extractErrorDetails } from "../spaces/shared";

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

type ScrollAnchor = { terminalKey: string; historyKey: string; line: number; atBottom: boolean };
type TerminalOutput = { text: string; historyKey: string };
type TerminalView = {
  host: HTMLElement;
  instance: Terminal;
  terminalKey: string;
  historyKey: string;
  rendered: string;
  pending: TerminalOutput | null;
  writing: boolean;
  disposed: boolean;
  anchor: ScrollAnchor | null;
  lastAnchor: ScrollAnchor | null;
};

function readScrollAnchor(view: TerminalView): ScrollAnchor {
  const active = view.instance.buffer.active;
  view.host.dataset.terminalViewportY = String(active.viewportY);
  view.host.dataset.terminalBaseY = String(active.baseY);
  return {
    terminalKey: view.terminalKey,
    historyKey: view.historyKey,
    line: active.viewportY,
    atBottom: active.viewportY === active.baseY,
  };
}

// A root font change can emit scroll events before the old renderer is disposed.
// Those positions describe mismatched cells and must not replace the last anchor.
function stableScrollAnchor(view: TerminalView): ScrollAnchor {
  const metrics = terminalFontMetrics(view.host);
  if (
    view.lastAnchor &&
    (view.instance.options.fontSize !== metrics.fontSize ||
      view.instance.options.lineHeight !== metrics.lineHeight ||
      view.instance.options.fontFamily !== (metrics.style.fontFamily || '"Courier New", monospace'))
  ) {
    return view.lastAnchor;
  }
  const anchor = readScrollAnchor(view);
  view.lastAnchor = anchor;
  return anchor;
}

/** Coalesce reads while xterm parses, without disposing a live scroll viewport. */
function flushTerminalOutput(view: TerminalView) {
  if (view.disposed || view.writing || !view.pending) return;
  const output = view.pending;
  view.pending = null;
  if (output.text === view.rendered && output.historyKey === view.historyKey) return;
  const changedPage = output.historyKey !== view.historyKey;
  const anchor = changedPage
    ? { terminalKey: view.terminalKey, historyKey: output.historyKey, line: 0, atBottom: false }
    : (view.anchor ?? stableScrollAnchor(view));
  const appending = !changedPage && output.text.startsWith(view.rendered);
  const text = appending ? output.text.slice(view.rendered.length) : output.text;
  view.anchor = anchor;
  view.writing = true;
  if (!appending) view.instance.reset();
  const complete = () => {
    if (view.disposed) return;
    view.rendered = output.text;
    view.historyKey = output.historyKey;
    if (anchor.atBottom) view.instance.scrollToBottom();
    else view.instance.scrollToLine(anchor.line);
    stableScrollAnchor(view);
    view.anchor = null;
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
  emptyLabel = "Aucun terminal PTY actif rattaché au daemon.",
  showInput = true,
  onInputSent,
  historyKey = "live",
}: TerminalPanelProps) {
  const xtermHostRef = useRef<HTMLDivElement | null>(null);
  const terminalViewRef = useRef<TerminalView | null>(null);
  const [rendererEpoch, setRendererEpoch] = useState(0);
  const scrollAnchorRef = useRef<ScrollAnchor | null>(null);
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
    let scaleObserver: MutationObserver | null = null;
    let disposed = false;
    let view: TerminalView | null = null;
    let measureContext: CanvasRenderingContext2D | null = null;
    const fonts = Reflect.get(host.ownerDocument, "fonts") as FontFaceSet | undefined;
    const fit = () => {
      if (!instance || disposed) return;
      const hostWidth = host.clientWidth;
      const { style, fontSize, lineHeight } = terminalFontMetrics(host);
      const fontFamily = style.fontFamily || '"Courier New", monospace';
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
        if (instance.cols !== cols) instance.resize(cols, 10);
      }
      host.dataset.terminalFontSize = String(instance.options.fontSize);
      host.dataset.terminalLineHeight = String(instance.options.lineHeight);
      host.dataset.terminalCols = String(instance.cols);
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
        fontFamily: style.fontFamily || '"Courier New", monospace',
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
        disposed: false,
        lastAnchor: null,
        anchor:
          saved?.terminalKey === terminalKey && saved.historyKey === initial.historyKey
            ? saved
            : null,
      };
      terminalViewRef.current = view;
      scrollSubscription = instance.onScroll(() => {
        if (view && !view.disposed) stableScrollAnchor(view);
      });
      stableScrollAnchor(view);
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
      fonts?.addEventListener("loadingdone", fit);
      void fonts?.ready.then(fit);
    } catch {
      // Environnement headless sans Canvas 2D (ex: jsdom) : le miroir texte accessible prend le relais.
      terminalViewRef.current = null;
    }

    return () => {
      disposed = true;
      if (view) {
        scrollAnchorRef.current = view.writing ? view.anchor : stableScrollAnchor(view);
        view.disposed = true;
      }
      scrollSubscription?.dispose();
      resizeObserver?.disconnect();
      scaleObserver?.disconnect();
      window.removeEventListener("resize", fit);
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
            <p className="mono" style={{ margin: "4px 0 0 0" }}>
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
      />

      <details className="local-disclosure terminal-text-view">
        <summary>Sortie en texte</summary>
        <pre className="mono space-code-preview" aria-label="Journal textuel borné du terminal">
          {lines.join("\n")}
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
        <p className="mono" style={{ marginTop: "8px", marginBottom: 0 }}>
          Dernier reçu : {lastReceipt.receipt_id} · état={lastReceipt.state} · rev=
          {lastReceipt.new_revision}
        </p>
      ) : null}
    </section>
  );
}
